//! The Codex backend against fake `codex` scripts: every report it makes, in order, and what
//! the fake was asked (argv, standard input, folder, how its environment differs from the
//! one the backend was given) are compared with the reference provider running the same
//! scripts (`parity/core/codex_run_subprocess.ts`).
//! The reference's own tests for the provider follow, then cancellation and process-tree
//! checks of the Rust side.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::cancel::CancelToken;
use ubume_core::config::runtime_types::ResolvedRuntimeConfig;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::provider_runtime::types::PromptPolicy;
use ubume_core::providers::codex_json_stream::is_file_change_row;
use ubume_core::providers::codex_subprocess::CodexSubprocessProvider;
use ubume_core::providers::codex_transcript::sanitize_codex_transcript;
use ubume_core::providers::types::{
    BackendProvider, BackendRunOptions, BenchmarkEvent, ProviderEvent, RunHandlers,
    ToolApprovalDecision, ToolApprovalRequest, ToolApprovalResult,
};
use ubume_core::workspace::conversation_store::{ConversationMessage, NativeSessionReference};
use ubume_core::workspace::project_instructions::ProjectInstructions;
use ubume_testkit::{FakeExecutable, IsolatedEnv, Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CaseOptions {
    prompt_policy: Option<PromptPolicy>,
    project_instructions: Option<ProjectInstructions>,
    conversation_history: Option<Vec<ConversationMessage>>,
    native_sessions: Option<Vec<NativeSessionReference>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    source: String,
    scenario: Value,
    options: CaseOptions,
    command_path: Option<String>,
    not_executable: bool,
    cancel_on: Option<String>,
    cancel_after_end: bool,
    events: Vec<Value>,
    log: Vec<Value>,
}

#[derive(Deserialize)]
struct Golden {
    runtime: ResolvedRuntimeConfig,
    cases: Vec<Case>,
}

// ─── Recording ───────────────────────────────────────────────────────────────────────────

/// Replaces start and end times of tool activity with 0, as the parity script does.
fn zero_times(mut value: Value) -> Value {
    if let Value::Object(record) = &mut value {
        for key in ["startedAt", "completedAt"] {
            if record.get(key).is_some_and(Value::is_number) {
                record.insert(key.to_string(), json!(0));
            }
        }
    }
    value
}

fn optional<T: serde::Serialize>(value: &Option<T>) -> Value {
    value
        .as_ref()
        .map_or(Value::Null, |value| serde_json::to_value(value).unwrap())
}

/// A report in the shape the parity script records.
fn record(event: &ProviderEvent) -> Option<Value> {
    let benchmark = |name: &str, context: Value| json!({ "kind": "benchmark", "name": name, "context": context });
    Some(match event {
        ProviderEvent::RunControl(_) => json!({ "kind": "runControl" }),
        ProviderEvent::Response(text) => json!({ "kind": "response", "text": text }),
        ProviderEvent::Error {
            message,
            raw_output,
            failure,
        } => json!({
            "kind": "error",
            "message": message,
            "rawOutput": optional(raw_output),
            "failure": optional(failure),
        }),
        ProviderEvent::Progress(update) => json!({ "kind": "progress", "update": update }),
        ProviderEvent::AssistantDelta(text) => json!({ "kind": "assistantDelta", "text": text }),
        ProviderEvent::FinalAnswerObserved(text) => {
            json!({ "kind": "finalAnswerObserved", "text": text })
        }
        // The reference has no rows for file changes.
        ProviderEvent::ToolActivity(activity) if is_file_change_row(activity) => return None,
        ProviderEvent::ToolActivity(activity) => {
            // Nor does it know the row details.
            let mut activity = activity.clone();
            *activity.details = Default::default();
            json!({
                "kind": "toolActivity",
                "activity": zero_times(serde_json::to_value(activity).unwrap()),
            })
        }
        ProviderEvent::NativeSession(session) => {
            json!({ "kind": "nativeSession", "session": session })
        }
        ProviderEvent::ProcessLifecycle(event) => {
            json!({ "kind": "processLifecycle", "event": event.id() })
        }
        ProviderEvent::Benchmark(event) => match event {
            BenchmarkEvent::ProviderPromptPrepared {
                policy,
                character_count,
            } => benchmark(
                "providerPromptPrepared",
                json!({ "policy": policy.id(), "characterCount": character_count }),
            ),
            BenchmarkEvent::ProviderPrepStart => benchmark("providerPrepStart", Value::Null),
            BenchmarkEvent::ProviderPrepComplete => benchmark("providerPrepComplete", Value::Null),
            BenchmarkEvent::CodexProcessSpawned { executable, argv } => benchmark(
                "codexProcessSpawned",
                json!({ "executable": executable, "argv": argv }),
            ),
            BenchmarkEvent::FirstStdout(observed) => benchmark("firstStdout", json!(observed)),
            BenchmarkEvent::FirstStderr(observed) => benchmark("firstStderr", json!(observed)),
            BenchmarkEvent::CodexProcessExit(code) => benchmark("codexProcessExit", json!(code)),
            BenchmarkEvent::CleanupStart => benchmark("cleanupStart", Value::Null),
            BenchmarkEvent::CleanupComplete { skipped } => {
                benchmark("cleanupComplete", json!({ "skipped": skipped }))
            }
        },
        _ => return None,
    })
}

/// Handlers that record every report, can cancel the run from inside a report, and say
/// when the run has answered or failed.
#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<Value>>,
    raw: Mutex<Vec<ProviderEvent>>,
    stopped: Mutex<Option<Latch>>,
    token: Mutex<Option<CancelToken>>,
    token_set: Condvar,
    cancelled: Mutex<bool>,
    cancel_on: Option<String>,
    cancel_after_end: bool,
    ended: Latch,
}

impl Recorder {
    fn new(cancel_on: Option<String>, cancel_after_end: bool) -> Arc<Recorder> {
        Arc::new(Recorder {
            cancel_on,
            cancel_after_end,
            ..Recorder::default()
        })
    }

    fn set_token(&self, token: CancelToken) {
        *self.token.lock().unwrap() = Some(token);
        self.token_set.notify_all();
    }

    fn cancel(&self) {
        {
            let mut cancelled = self.cancelled.lock().unwrap();
            if *cancelled {
                return;
            }
            *cancelled = true;
        }
        let mut token = self.token.lock().unwrap();
        while token.is_none() {
            token = self.token_set.wait(token).unwrap();
        }
        let token = token.clone().unwrap();
        token.cancel();
        self.ended.set();
    }

    /// Waits for the answer or failure (or the cancellation), then for the run to release
    /// everything, then a little longer for stray reports.
    fn settle(&self) {
        assert!(
            self.ended.wait_timeout(Duration::from_secs(30)),
            "the run ends: {:#?}",
            self.events()
        );
        let stopped = self.stopped.lock().unwrap().clone().expect("a run control");
        assert!(
            stopped.wait_timeout(Duration::from_secs(30)),
            "the run stops: {:#?}",
            self.events()
        );
        thread::sleep(Duration::from_millis(300));
    }

    fn events(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }

    fn raw(&self) -> Vec<ProviderEvent> {
        self.raw.lock().unwrap().clone()
    }
}

impl RunHandlers for Recorder {
    fn event(&self, event: ProviderEvent) {
        if let ProviderEvent::RunControl(control) = &event {
            *self.stopped.lock().unwrap() = Some(control.stopped.clone());
        }
        let terminal = matches!(
            event,
            ProviderEvent::Response(_) | ProviderEvent::Error { .. }
        );
        let recorded = record(&event);
        self.raw.lock().unwrap().push(event);
        let Some(recorded) = recorded else { return };
        let kind = recorded["kind"].as_str().unwrap_or_default().to_string();
        self.events.lock().unwrap().push(recorded);
        if self.cancel_on.as_deref() == Some(kind.as_str()) {
            self.cancel();
        }
        if terminal {
            if self.cancel_after_end {
                self.cancel();
            }
            self.ended.set();
        }
    }

    fn tool_approval(
        &self,
        _request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        ToolApprovalResult::Decision(ToolApprovalDecision::Deny)
    }
}

// ─── Running ─────────────────────────────────────────────────────────────────────────────

fn host(env: &IsolatedEnv) -> Host {
    let platform = Platform::current();
    let mut vars: Vec<(String, String)> = env
        .vars()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    vars.push(("UBUME_PARITY_MARKER".into(), "on".into()));
    let home = env.home().to_string_lossy().into_owned();
    let cwd = env.project().to_string_lossy().into_owned();
    Host::new(platform, Env::from_pairs(platform, vars), &home, &cwd)
}

fn runtime_for(base: &ResolvedRuntimeConfig, command_path: &Path) -> ResolvedRuntimeConfig {
    let mut runtime = base.clone();
    runtime.codex_command_path = Some(command_path.to_string_lossy().into_owned());
    runtime
}

fn options(runtime: ResolvedRuntimeConfig, root: &str) -> BackendRunOptions {
    BackendRunOptions {
        runtime,
        workspace_root: root.to_string(),
        project_instructions: None,
        prompt_policy: Some(PromptPolicy::Raw),
        run_intent: None,
        approval_surface: None,
        conversation_history: None,
        native_sessions: None,
        local_context_checkpoint: None,
        image_attachments: None,
    }
}

fn start(
    host: &Host,
    prompt: &str,
    options: BackendRunOptions,
    recorder: &Arc<Recorder>,
) -> CancelToken {
    let provider = CodexSubprocessProvider::new(host.clone());
    let token = provider
        .run(
            prompt,
            options,
            Arc::clone(recorder) as Arc<dyn RunHandlers>,
        )
        .expect("the Codex backend runs");
    recorder.set_token(token.clone());
    token
}

fn replace_root(value: Value, root: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace(root, "<root>")),
        Value::Array(items) => items
            .into_iter()
            .map(|item| replace_root(item, root))
            .collect(),
        Value::Object(record) => Value::Object(
            record
                .into_iter()
                .map(|(key, item)| (key, replace_root(item, root)))
                .collect(),
        ),
        other => other,
    }
}

/// The prelude every parity scenario shares, for tests that write their own steps.
fn scenario_source(steps: &str) -> String {
    let golden: Golden = load_golden("core", "codex_run_subprocess.json");
    let source = &golden.cases[0].source;
    let prelude_end = source
        .find("log({ args, stdin")
        .and_then(|start| source[start..].find('\n').map(|end| start + end + 1))
        .expect("the shared prelude");
    format!("{}{steps}\n}})();\n", &source[..prelude_end])
}

struct Outcome {
    events: Vec<Value>,
    log: Vec<Value>,
}

/// Runs a case with every wait of its fake `patience` times as long. The waits only keep
/// what the fake writes to its two outputs in order.
fn run_case(golden: &Golden, case: &Case, patience: u32) -> Outcome {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let timer = "setTimeout(resolve, ms)";
    assert!(case.source.contains(timer), "{}: no timer", case.name);
    let longer = format!("setTimeout(resolve, ms * {patience})");
    let source = case.source.replace(timer, &longer);
    let fake = FakeExecutable::new("codex", &source, &case.scenario);
    if case.not_executable {
        std::fs::set_permissions(fake.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let root = fake
        .dir()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let command_path = match &case.command_path {
        Some(relative) => Path::new(&root).join(relative),
        None => fake.path().to_path_buf(),
    };
    let mut run_options = options(runtime_for(&golden.runtime, &command_path), &root);
    if let Some(policy) = case.options.prompt_policy {
        run_options.prompt_policy = Some(policy);
    }
    run_options.project_instructions =
        case.options.project_instructions.clone().map(|mut found| {
            found.path = found.path.replace("<root>", &root);
            found
        });
    run_options.conversation_history = case.options.conversation_history.clone();
    run_options.native_sessions = case.options.native_sessions.clone();

    let recorder = Recorder::new(case.cancel_on.clone(), case.cancel_after_end);
    start(&host, "fixture prompt", run_options, &recorder);
    recorder.settle();
    let mut raw_log = fake.read_log();
    for entry in &mut raw_log {
        env_changes(&host, entry);
    }
    let mut events = recorder.events();
    count_prompts_with_placeholder_root(&mut events, &raw_log, &root);
    let events = events
        .into_iter()
        .map(|event| replace_root(event, &root))
        .collect();
    let log = raw_log
        .into_iter()
        .map(|entry| replace_root(entry, &root))
        .collect();
    Outcome { events, log }
}

/// A variable a macOS process sets for itself at start when it did not inherit one.
const SELF_SET: &str = "__CF_USER_TEXT_ENCODING";

/// Replaces the environment a fake logged with how it differs from the host's, as the parity
/// script does: variables added or changed, then those removed, each sorted by name.
fn env_changes(host: &Host, entry: &mut Value) {
    let Some(Value::Object(child)) = entry.get("env").cloned() else {
        return;
    };
    let parent: std::collections::BTreeMap<&str, &str> = host.env.iter().collect();
    let mut keys: Vec<&String> = child.keys().collect();
    keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let mut added = serde_json::Map::new();
    for key in keys {
        if key == SELF_SET && !parent.contains_key(key.as_str()) {
            continue;
        }
        if parent.get(key.as_str()).copied() != child[key].as_str() {
            added.insert(key.clone(), child[key].clone());
        }
    }
    let mut removed: Vec<&str> = parent
        .keys()
        .copied()
        .filter(|key| !child.contains_key(*key))
        .collect();
    removed.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    entry["env"] = json!({ "added": added, "removed": removed });
}

/// Counts each reported prompt length as if the temporary folder were written `<root>`, as
/// the parity script does: the n-th prompt report goes with the n-th prompt the fake received.
fn count_prompts_with_placeholder_root(events: &mut [Value], log: &[Value], root: &str) {
    let utf16 = |text: &str| text.encode_utf16().count() as i64;
    let mut prompts = log
        .iter()
        .filter_map(|entry| entry.get("stdin").and_then(Value::as_str));
    for event in events.iter_mut() {
        if event.get("kind").and_then(Value::as_str) != Some("benchmark")
            || event.get("name").and_then(Value::as_str) != Some("providerPromptPrepared")
        {
            continue;
        }
        let Some(prompt) = prompts.next() else {
            continue;
        };
        let Some(count) = event.pointer_mut("/context/characterCount") else {
            continue;
        };
        let Some(value) = count.as_i64() else {
            continue;
        };
        let occurrences = prompt.matches(root).count() as i64;
        *count = json!(value + occurrences * (utf16("<root>") - utf16(root)));
    }
}

/// Runs every case of `golden`, at most `parallel` at a time, and compares each run with the
/// reference's. On a busy computer the two outputs of a fake can be read in another order than
/// they were written in, so a run that differs is made again, alone and with longer waits; that
/// one counts.
fn replay(file: &str, parallel: usize) {
    let golden: Golden = load_golden("core", file);
    let outcomes: Vec<Outcome> = golden
        .cases
        .chunks(parallel)
        .flat_map(|batch| {
            thread::scope(|scope| {
                let handles: Vec<_> = batch
                    .iter()
                    .map(|case| scope.spawn(|| run_case(&golden, case, 1)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap())
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut report = Report::default();
    for (case, mut outcome) in golden.cases.iter().zip(outcomes) {
        if outcome.events != case.events || outcome.log != case.log {
            println!("{}: once more, with longer waits", case.name);
            outcome = run_case(&golden, case, 8);
        }
        report.check(
            || format!("{}: event count", case.name),
            outcome.events.len(),
            case.events.len(),
        );
        for (index, (got, want)) in outcome.events.iter().zip(&case.events).enumerate() {
            report.check(
                || format!("{}: event {index}", case.name),
                got.clone(),
                want.clone(),
            );
        }
        report.check(
            || format!("{}: what the fake was asked", case.name),
            outcome.log,
            case.log.clone(),
        );
    }
    report.finish(file.trim_end_matches(".json"));
}

#[test]
fn runs_report_exactly_what_the_reference_reports() {
    replay("codex_run_subprocess.json", 8);
}

/// Seeded streams: every kind of event and unknown ones, malformed lines, CRLF endings, huge
/// lines and standard error, with standard output cut at arbitrary byte positions.
#[test]
fn generated_streams_report_exactly_what_the_reference_reports() {
    replay("codex_run_streams.json", 10);
}

// ─── The reference's tests ───────────────────────────────────────────────────────────────

struct FakeRun {
    response: Option<String>,
    error: Option<String>,
    raw_stderr: Option<String>,
    deltas: String,
    tools: Vec<ubume_core::session::types::RunToolActivity>,
    events: Vec<ProviderEvent>,
}

/// Runs the backend against a fake `codex` whose steps follow the shared prelude, with the
/// default runtime and a raw prompt, as the reference's `runFakeCodex` does.
fn run_fake_codex(steps: &str) -> FakeRun {
    let golden: Golden = load_golden("core", "codex_run_subprocess.json");
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new("codex", &scenario_source(steps), &json!({ "help": null }));
    let root = fake
        .dir()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let recorder = Recorder::new(None, false);
    start(
        &host,
        "fixture prompt",
        options(runtime_for(&golden.runtime, fake.path()), &root),
        &recorder,
    );
    recorder.settle();
    let events = recorder.raw();
    let mut run = FakeRun {
        response: None,
        error: None,
        raw_stderr: None,
        deltas: String::new(),
        tools: Vec::new(),
        events: events.clone(),
    };
    for event in events {
        match event {
            ProviderEvent::Response(text) => run.response = Some(text),
            ProviderEvent::Error {
                message,
                raw_output,
                ..
            } => {
                run.error = Some(message);
                run.raw_stderr = raw_output;
            }
            ProviderEvent::AssistantDelta(text) => run.deltas.push_str(&text),
            ProviderEvent::ToolActivity(activity) => run.tools.push(activity),
            _ => {}
        }
    }
    run
}

#[test]
fn json_mode_reassembles_multibyte_answers_split_across_reads() {
    let answer = "Résumé 漢字 👩🏽‍💻 done";
    let run = run_fake_codex(&format!(
        r#"
const bytes = Buffer.from(JSON.stringify({{ type: "item.completed", item: {{ id: "a", type: "agent_message", text: {answer} }} }}) + "\n");
for (let i = 0; i < bytes.length; i += 3) {{ await out(bytes.subarray(i, i + 3)); await sleep(1); }}
await out(JSON.stringify({{ type: "turn.completed" }}) + "\n");
"#,
        answer = serde_json::to_string(answer).unwrap()
    ));
    assert_eq!(run.error, None);
    assert_eq!(run.response.as_deref(), Some(answer));
    assert_eq!(run.deltas, answer);
}

#[test]
fn json_mode_streams_large_tool_output_and_still_returns_the_parsed_answer() {
    let run = run_fake_codex(
        r#"
const output = "o".repeat(64 * 1024);
for (let i = 0; i < 160; i++) await line({ type: "item.completed", item: { id: "tool-" + i, type: "command_execution", command: "cat", status: "completed", aggregated_output: output, exit_code: 0 } });
await line({ type: "item.completed", item: { id: "a", type: "agent_message", text: "large run answer" } });
await out(JSON.stringify({ type: "turn.completed" }) + "\n");
"#,
    );
    assert_eq!(run.response.as_deref(), Some("large run answer"));
    assert!(run.tools.len() >= 160);
    assert!(run.tools.iter().all(|tool| {
        tool.output
            .as_ref()
            .map_or(0, |output| ubume_text::js::utf16_len(output))
            == 64 * 1024
    }));
}

#[test]
fn json_mode_without_an_answer_keeps_the_transcript_fallback() {
    let run = run_fake_codex(
        r#"
await line({ type: "item.completed", item: { id: "t", type: "command_execution", command: "ls", status: "completed", aggregated_output: "a.txt", exit_code: 0 } });
await err("warning: something odd\n");
"#,
    );
    assert_eq!(run.error, None);
    let event = json!({
        "type": "item.completed",
        "item": {
            "id": "t",
            "type": "command_execution",
            "command": "ls",
            "status": "completed",
            "aggregated_output": "a.txt",
            "exit_code": 0,
        },
    });
    // The two texts come through two pipes, so either can arrive first.
    let warning = "warning: something odd";
    let either = [
        format!("{event}\n{warning}\n"),
        format!("{warning}\n{event}\n"),
    ]
    .map(|raw| Some(sanitize_codex_transcript(&raw)));
    assert!(either.contains(&run.response), "{:?}", run.response);
}

#[test]
fn an_unsupported_json_flag_falls_back_to_the_legacy_transcript() {
    let run = run_fake_codex(
        r#"
if (args.includes("--experimental-json")) { await err("error: unexpected argument '--experimental-json' found\n"); process.exit(2); }
await out("codex\nLegacy transcript answer\n");
"#,
    );
    assert_eq!(run.error, None);
    assert!(
        run.response
            .as_deref()
            .unwrap_or_default()
            .contains("Legacy transcript answer")
    );
}

#[test]
fn failure_diagnostics_keep_the_start_and_end_of_very_large_stderr() {
    let run = run_fake_codex(
        r#"
await err("FIRST-LINE\n");
const block = "e".repeat(64 * 1024 - 1) + "\n";
for (let i = 0; i < 48; i++) await err(block);
await err("LAST-LINE\n");
process.exit(1);
"#,
    );
    let error = run.error.unwrap_or_default();
    assert!(error.contains("exited with code 1"), "{error}");
    let raw = run.raw_stderr.unwrap_or_default();
    assert!(raw.starts_with("FIRST-LINE"));
    assert!(raw.trim_end().ends_with("LAST-LINE"));
    assert!(raw.contains("characters of output omitted"));
    assert!(raw.len() < 1024 * 1024 * 11 / 10);
}

#[test]
fn a_structured_output_line_over_8_mib_ends_the_run_once_and_stops_the_process() {
    let run = run_fake_codex(
        r#"
log({ pid: process.pid });
const block = "x".repeat(1024 * 1024);
for (let i = 0; i < 9; i++) await out(block);
setInterval(() => {}, 1000);
await sleep(60000);
"#,
    );
    let errors: Vec<_> = run
        .events
        .iter()
        .filter(|event| matches!(event, ProviderEvent::Error { .. }))
        .collect();
    assert_eq!(errors.len(), 1, "{:?}", run.events.len());
    assert_eq!(
        run.error.as_deref(),
        Some("Codex CLI output line exceeded 8 MiB limit.")
    );
    assert_eq!(run.response, None);
}

// The reference checks the next four properties by reading its own source text; here each
// is checked by what the run does.

/// One run of a fake with the given full source (not the shared prelude), returning the
/// recorder once the run has settled, the fake and its folder.
fn run_source(
    source: &str,
    prompt: &str,
    policy: Option<PromptPolicy>,
    not_executable: bool,
    cancel_after_end: bool,
) -> (Arc<Recorder>, FakeExecutable, Host) {
    let golden: Golden = load_golden("core", "codex_run_subprocess.json");
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new("codex", source, &json!({ "help": null }));
    if not_executable {
        std::fs::set_permissions(fake.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let root = fake
        .dir()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut run_options = options(runtime_for(&golden.runtime, fake.path()), &root);
    run_options.prompt_policy = policy;
    let recorder = Recorder::new(None, cancel_after_end);
    start(&host, prompt, run_options, &recorder);
    recorder.settle();
    (recorder, fake, host)
}

fn lifecycle_events(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event["kind"].as_str() {
            Some("processLifecycle") => event["event"].as_str().map(str::to_string),
            Some("benchmark") if event["name"].as_str().unwrap_or("").starts_with("cleanup") => {
                Some(event["name"].as_str().unwrap_or_default().to_string())
            }
            Some(kind @ ("response" | "error")) => Some(kind.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn codex_subprocess_attaches_output_handlers_before_writing_stdin() {
    // The fake floods standard error and writes an event before it reads a prompt larger
    // than a pipe holds; the run completes only if output is read while the prompt is
    // still being written.
    let source = r#"
const args = process.argv.slice(2);
if (args.includes("--help")) { console.log("Usage: codex exec [OPTIONS]\n  -c, --config <key=value>"); process.exit(0); }
const write = (stream, text) => new Promise((resolve, reject) => stream.write(text, (error) => (error ? reject(error) : resolve())));
(async () => {
  await write(process.stdout, JSON.stringify({ type: "thread.started", thread_id: "early-thread" }) + "\n");
  for (let i = 0; i < 2000; i++) await write(process.stderr, "early " + i + " " + "x".repeat(500) + "\n");
  let stdin = "";
  for await (const chunk of process.stdin) stdin += chunk;
  await write(process.stdout, JSON.stringify({ type: "item.completed", item: { id: "a", type: "agent_message", text: String(stdin.length) } }) + "\n");
  await write(process.stdout, JSON.stringify({ type: "turn.completed" }) + "\n");
})();
"#;
    let prompt = "p".repeat(1_000_000);
    let (recorder, _fake, _host) =
        run_source(source, &prompt, Some(PromptPolicy::Raw), false, false);
    let events = recorder.raw();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ProviderEvent::Response(text) if text == "1000000")),
        "the whole prompt reached the fake"
    );
    let stderr: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::Progress(update) if update.id.starts_with("stderr-") => {
                Some(update.text.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(stderr.len(), 2000, "every early diagnostic line was read");
    assert!(stderr[0].starts_with("early 0 "));
    assert!(stderr[1999].starts_with("early 1999 "));
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::NativeSession(session) if session.session_id == "early-thread"
    )));
}

#[test]
fn codex_subprocess_supports_raw_prompt_passthrough_before_wrapped_prompt_fallback() {
    let golden: Golden = load_golden("core", "codex_run_subprocess.json");
    let steps = r#"
await line({ type: "item.completed", item: { id: "a", type: "agent_message", text: "ok" } });
await line({ type: "turn.completed" });
"#;
    let source = scenario_source(steps);
    for (policy, reported) in [
        (Some(PromptPolicy::Raw), "raw"),
        (Some(PromptPolicy::Wrapped), "wrapped"),
        (None, "wrapped"),
    ] {
        let (recorder, fake, _host) = run_source(&source, "fixture prompt", policy, false, false);
        let stdin = fake
            .read_log()
            .into_iter()
            .find_map(|entry| entry["stdin"].as_str().map(str::to_string))
            .expect("the fake received a prompt");
        let expected = if reported == "raw" {
            "fixture prompt".to_string()
        } else {
            ubume_core::codex::codex_prompt::build_codex_prompt(
                "fixture prompt",
                ubume_core::codex::codex_prompt::PromptRuntime::Resolved(&golden.runtime),
                None,
            )
        };
        assert_eq!(stdin, expected, "{policy:?}");
        let prepared = recorder
            .events()
            .into_iter()
            .find(|event| event["name"] == "providerPromptPrepared")
            .expect("the prompt is reported");
        assert_eq!(
            prepared["context"],
            json!({
                "policy": reported,
                "characterCount": ubume_text::js::utf16_len(&expected),
            })
        );
    }
}

#[test]
fn codex_subprocess_cleanup_skips_kill_after_process_close() {
    let steps = r#"
log({ pid: process.pid });
await line({ type: "item.completed", item: { id: "a", type: "agent_message", text: "done" } });
await line({ type: "turn.completed" });
"#;
    let (recorder, _fake, _host) = run_source(
        &scenario_source(steps),
        "fixture prompt",
        Some(PromptPolicy::Raw),
        false,
        true,
    );
    let events = recorder.events();
    assert_eq!(
        events[events.len() - 3..],
        [
            json!({ "kind": "benchmark", "name": "cleanupStart", "context": null }),
            json!({ "kind": "processLifecycle", "event": "cleanup" }),
            json!({ "kind": "benchmark", "name": "cleanupComplete", "context": { "skipped": true } }),
        ]
    );
}

#[test]
fn codex_subprocess_reports_lifecycle_boundaries_for_terminal_title_reassertion() {
    let answer = r#"
await line({ type: "item.completed", item: { id: "a", type: "agent_message", text: "done" } });
await line({ type: "turn.completed" });
"#;
    let (recorder, _fake, _host) = run_source(
        &scenario_source(answer),
        "fixture prompt",
        Some(PromptPolicy::Raw),
        false,
        true,
    );
    assert_eq!(
        lifecycle_events(&recorder.events()),
        [
            "before-spawn",
            "spawned",
            "exit",
            "response",
            "cleanupStart",
            "cleanup",
            "cleanupComplete",
        ]
    );

    let (recorder, _fake, _host) = run_source(
        &scenario_source(""),
        "fixture prompt",
        Some(PromptPolicy::Raw),
        true,
        false,
    );
    assert_eq!(
        lifecycle_events(&recorder.events()),
        ["before-spawn", "spawned", "error", "error", "exit"]
    );
}

// ─── Cancellation and the process tree ───────────────────────────────────────────────────

fn pid_alive(pid: i64) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether `pid` has ended, or does so within a few seconds: a killed process needs a moment to
/// go. One that has ended but was not collected yet counts as ended, as an orphan waits for
/// whatever process adopted it.
fn pid_ends(pid: i64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps starts");
        let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if state.is_empty() || state.starts_with('Z') {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Starts a fake that launches a grandchild in its process group which ignores the polite
/// stop, waits until the grandchild is ready, logs both ids and streams one delta; the run is
/// cancelled at that delta.
fn cancel_with_grandchild(ignore_term: bool) -> (Vec<Value>, Duration) {
    let golden: Golden = load_golden("core", "codex_run_subprocess.json");
    let env = IsolatedEnv::new();
    let host = host(&env);
    let steps = format!(
        r#"
{}
const child = require("node:child_process").spawn(process.execPath, ["-e", "process.on('SIGTERM', () => {{}}); console.log('ready'); setInterval(() => {{}}, 1000);"], {{ stdio: ["ignore", "pipe", "ignore"] }});
await new Promise((resolve) => child.stdout.once("data", resolve));
log({{ pid: process.pid, grandchild: child.pid }});
await line({{ type: "item.updated", item: {{ id: "item_1", type: "agent_message", text: "Partial" }} }});
setInterval(() => {{}}, 1000);
await new Promise(() => {{}});
"#,
        if ignore_term {
            "process.on(\"SIGTERM\", () => {});"
        } else {
            ""
        }
    );
    let fake = FakeExecutable::new("codex", &scenario_source(&steps), &json!({ "help": null }));
    let root = fake
        .dir()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let recorder = Recorder::new(Some("assistantDelta".into()), false);
    start(
        &host,
        "fixture prompt",
        options(runtime_for(&golden.runtime, fake.path()), &root),
        &recorder,
    );
    assert!(recorder.ended.wait_timeout(Duration::from_secs(30)));
    let cancelled_at = Instant::now();
    let stopped = recorder.stopped.lock().unwrap().clone().unwrap();
    assert!(
        stopped.wait_timeout(Duration::from_secs(30)),
        "the run stops"
    );
    let took = cancelled_at.elapsed();
    let ids = fake
        .read_log()
        .into_iter()
        .find(|entry| entry.get("grandchild").is_some())
        .expect("the fake logs its process ids");
    for key in ["pid", "grandchild"] {
        let pid = ids[key].as_i64().unwrap();
        assert!(
            pid_ends(pid),
            "{key} {pid} is gone once the run has stopped"
        );
    }
    (recorder.events(), took)
}

#[test]
fn cancelling_stops_the_whole_process_tree() {
    let (events, took) = cancel_with_grandchild(false);
    let tail: Vec<Value> = events[events.len() - 4..].to_vec();
    assert_eq!(
        tail,
        [
            json!({ "kind": "benchmark", "name": "cleanupStart", "context": null }),
            json!({ "kind": "processLifecycle", "event": "cleanup" }),
            json!({ "kind": "benchmark", "name": "cleanupComplete", "context": { "skipped": false } }),
            json!({ "kind": "processLifecycle", "event": "exit" }),
        ]
    );
    // The grandchild ignores the polite stop, so the group is killed after the delay.
    assert!(took >= Duration::from_millis(1400), "{took:?}");
}

#[test]
fn cancelling_a_process_that_ignores_the_polite_stop_kills_it() {
    let (events, took) = cancel_with_grandchild(true);
    assert_eq!(
        events.last(),
        Some(&json!({ "kind": "processLifecycle", "event": "exit" }))
    );
    assert!(took >= Duration::from_millis(1400), "{took:?}");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn cancelling_a_process_that_obeys_stops_without_waiting_for_the_kill() {
    let golden: Golden = load_golden("core", "codex_run_subprocess.json");
    let env = IsolatedEnv::new();
    let host = host(&env);
    let steps = r#"
log({ pid: process.pid });
await line({ type: "item.updated", item: { id: "item_1", type: "agent_message", text: "Partial" } });
setInterval(() => {}, 1000);
await new Promise(() => {});
"#;
    let fake = FakeExecutable::new("codex", &scenario_source(steps), &json!({ "help": null }));
    let root = fake
        .dir()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let recorder = Recorder::new(Some("assistantDelta".into()), false);
    start(
        &host,
        "fixture prompt",
        options(runtime_for(&golden.runtime, fake.path()), &root),
        &recorder,
    );
    assert!(recorder.ended.wait_timeout(Duration::from_secs(30)));
    let cancelled_at = Instant::now();
    let stopped = recorder.stopped.lock().unwrap().clone().unwrap();
    assert!(stopped.wait_timeout(Duration::from_secs(30)));
    assert!(cancelled_at.elapsed() < Duration::from_millis(1400));
    let pid = fake
        .read_log()
        .into_iter()
        .find_map(|entry| entry.get("pid").and_then(Value::as_i64))
        .unwrap();
    assert!(!pid_alive(pid));
}

#[test]
fn cancelling_from_another_thread_while_output_streams_is_safe() {
    let golden: Golden = load_golden("core", "codex_run_subprocess.json");
    let env = IsolatedEnv::new();
    let host = host(&env);
    let steps = r#"
for (let i = 0; ; i++) {
  await line({ type: "item.updated", item: { id: "item_1", type: "agent_message", text: "x".repeat(i % 50) } });
  await err("progress line " + i + "\n");
}
"#;
    let fake = FakeExecutable::new("codex", &scenario_source(steps), &json!({ "help": null }));
    let root = fake
        .dir()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let recorder = Recorder::new(None, false);
    let token = start(
        &host,
        "fixture prompt",
        options(runtime_for(&golden.runtime, fake.path()), &root),
        &recorder,
    );
    thread::sleep(Duration::from_millis(600));
    token.cancel();
    let stopped = recorder.stopped.lock().unwrap().clone().unwrap();
    assert!(stopped.wait_timeout(Duration::from_secs(30)));
    thread::sleep(Duration::from_millis(200));
    let events = recorder.events();
    let cleanup = events
        .iter()
        .position(|event| event["name"] == "cleanupStart")
        .expect("the cleanup is reported");
    // Nothing but the close is reported after the cleanup.
    let after: Vec<&Value> = events[cleanup..]
        .iter()
        .filter(|event| event["kind"] != "benchmark" && event["kind"] != "processLifecycle")
        .collect();
    assert!(after.is_empty(), "{after:?}");
    assert!(
        events
            .iter()
            .all(|event| event["kind"] != "response" && event["kind"] != "error"),
        "a cancelled run neither answers nor fails"
    );
}

// ─── Lines the reference cannot read ─────────────────────────────────────────────────────

#[test]
fn an_event_the_parser_cannot_read_is_treated_as_plain_output() {
    // The reference's parser throws on an item event without an item, which ends the
    // reference app; here the line is read as plain output instead.
    let run = run_fake_codex(
        r#"
await line({ type: "thread.started", thread_id: "t-1" });
await line({ type: "item.completed" });
await line({ type: "item.completed", item: { id: "a", type: "agent_message", text: "Still answered." } });
await line({ type: "turn.completed" });
"#,
    );
    assert_eq!(run.error, None);
    assert_eq!(run.response.as_deref(), Some("Still answered."));
    assert!(run.events.iter().any(|event| matches!(
        event,
        ProviderEvent::Progress(update) if update.text == r#"{"type":"item.completed"}"#
    )));
}

#[test]
fn an_unreadable_first_event_switches_to_the_transcript() {
    let run = run_fake_codex(
        r#"
await line({ type: "item.completed" });
await out("codex\nTranscript answer\n");
"#,
    );
    assert_eq!(run.error, None);
    assert_eq!(run.response.as_deref(), Some("Transcript answer"));
}
