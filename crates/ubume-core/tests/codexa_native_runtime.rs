//! Replays `golden/core/codexa_native_runtime.json`: both Codexa worker adapters run end to
//! end against the fake workers stored in the golden (Node scripts that speak each
//! protocol), scenario by scenario in the reference's order. Every run's reports, the
//! workers' logs of their arguments and requests, and the diagnostics file are compared.
//!
//! The reference reads its environment on every run; here a runtime reads the environment of
//! its host, so a scenario with its own environment runs on a runtime of its own.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ubume_core::cancel::CancelToken;
use ubume_core::clock::SystemClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::provider_runtime::codexa_native::{CodexaCupyRuntime, CodexaNativeRuntime};
use ubume_core::provider_runtime::types::{ProviderChatRequest, ProviderRuntime};
use ubume_core::providers::types::{
    ProviderEvent, RecordingHandlers, RunHandlers, SharedRunHandlers, ToolApprovalRequest,
    ToolApprovalResult,
};
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

/// How long one run may take before the test gives up on it.
const RUN_LIMIT: Duration = Duration::from_secs(60);

/// Records a run's reports as the parity script does, and cancels the run when a progress
/// update contains the scenario's trigger.
struct Recorder {
    events: Mutex<Vec<Value>>,
    stopped: Mutex<Option<Latch>>,
    cancel_on: Option<String>,
    token: Mutex<Option<CancelToken>>,
    cancel_pending: AtomicBool,
    approvals: Arc<RecordingHandlers>,
}

impl Recorder {
    fn new(cancel_on: Option<String>) -> Arc<Recorder> {
        Arc::new(Recorder {
            events: Mutex::new(Vec::new()),
            stopped: Mutex::new(None),
            cancel_on,
            token: Mutex::new(None),
            cancel_pending: AtomicBool::new(false),
            approvals: RecordingHandlers::new(),
        })
    }

    fn push(&self, kind: &str, value: Value) {
        self.events
            .lock()
            .unwrap()
            .push(serde_json::json!([kind, value]));
    }

    fn cancel(&self) {
        match self.token.lock().unwrap().as_ref() {
            Some(token) => token.cancel(),
            None => self.cancel_pending.store(true, Ordering::SeqCst),
        }
    }

    fn adopt(&self, token: CancelToken) {
        *self.token.lock().unwrap() = Some(token.clone());
        if self.cancel_pending.load(Ordering::SeqCst) {
            token.cancel();
        }
    }

    fn wait(&self, label: &str) {
        let stopped = self.stopped.lock().unwrap().clone();
        let stopped = stopped.unwrap_or_else(|| panic!("{label}: no run control was reported"));
        assert!(
            stopped.wait_timeout(RUN_LIMIT),
            "{label}: the run never stopped"
        );
    }

    fn events(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }
}

impl RunHandlers for Recorder {
    fn event(&self, event: ProviderEvent) {
        match event {
            ProviderEvent::RunControl(control) => {
                *self.stopped.lock().unwrap() = Some(control.stopped);
            }
            ProviderEvent::Progress(update) => {
                let trigger = self
                    .cancel_on
                    .as_ref()
                    .is_some_and(|needle| update.text.contains(needle.as_str()));
                self.push("progress", json(&update));
                if trigger {
                    self.cancel();
                }
            }
            ProviderEvent::AssistantDelta(text) => self.push("delta", Value::String(text)),
            ProviderEvent::GenerationMetadata(metadata) => self.push("metadata", json(&*metadata)),
            ProviderEvent::ContextUsage(usage) => self.push("context", json(&usage)),
            ProviderEvent::ProcessLifecycle(event) => self.push("lifecycle", json(&event)),
            ProviderEvent::FinalAnswerObserved(text) => self.push("final", Value::String(text)),
            ProviderEvent::Response(text) => self.push("response", Value::String(text)),
            ProviderEvent::Error { message, .. } => self.push("error", Value::String(message)),
            other => self.push("unexpected", Value::String(format!("{other:?}"))),
        }
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        self.approvals.tool_approval(request, withdrawn)
    }
}

fn json<T: serde::Serialize>(value: &T) -> Value {
    ubume_json::to_value(value).unwrap()
}

/// A value as the reference writes it: numbers in JavaScript form.
fn norm(value: &Value) -> Value {
    serde_json::from_str(&ubume_json::stringify(value)).unwrap()
}

fn platform() -> Platform {
    Platform::current()
}

struct Fixture {
    _dir: tempfile::TempDir,
    isolated: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn root(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }

    fn substitute(&self, value: &Value) -> Value {
        serde_json::from_str(
            &serde_json::to_string(value)
                .unwrap()
                .replace("<ROOT>", &self.root()),
        )
        .unwrap()
    }

    fn normalize(&self, value: &Value) -> Value {
        let text = ubume_json::stringify(value)
            .replace(&self.root(), "<ROOT>")
            .replace(self.isolated.to_str().unwrap(), "<ISOLATED>");
        norm(&serde_json::from_str(&text).unwrap())
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The fixture the parity script builds: a model project whose checkpoint files name the
/// fake worker's startup behaviour, one registry per behaviour, and the CuPy files.
fn build_fixture(golden: &Value) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let isolated = dir.path().canonicalize().unwrap();
    for folder in ["home", "data"] {
        fs::create_dir_all(isolated.join(folder)).unwrap();
    }
    let root = isolated.join("fixture");
    write(
        &root.join("scripts/native_chat_bridge.py"),
        "# stands in for the worker\n",
    );
    write(&root.join("tokenizer.json"), "fixture");
    write(&root.join("not-executable"), "fixture");
    let models = ubume_core::provider_runtime::codexa_native_config::CODEXA_MODELS;
    let tokenizer = ubume_core::provider_runtime::codexa_native_config::CODEXA_TOKENIZER_SHA256;
    let modes: Vec<String> = golden["modes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|mode| mode.as_str().unwrap().to_string())
        .collect();
    for mode in &modes {
        let mut entries = serde_json::Map::new();
        for model in &models {
            let path = root.join(format!("checkpoints/{mode}/{}.pt", model.id));
            write(&path, mode);
            write(
                &PathBuf::from(format!("{}.sha256", path.display())),
                &format!("{}  {}.pt\n", model.sha256, model.id),
            );
            entries.insert(
                model.id.to_string(),
                serde_json::json!({ "path": format!("checkpoints/{mode}/{}.pt", model.id), "sha256": model.sha256 }),
            );
        }
        let registry = serde_json::json!({
            "format": "codexa-native-registry-v1",
            "tokenizer": "tokenizer.json",
            "tokenizer_sha256": tokenizer,
            "models": entries,
        });
        write(
            &root.join(format!("registry-{mode}.json")),
            &serde_json::to_string(&registry).unwrap(),
        );
    }
    fs::copy(
        root.join("registry-ready.json"),
        root.join("artifacts.codexa-native.local.json"),
    )
    .unwrap();
    write(
        &root.join("cupy/scripts/codexa_cupy_bridge.py"),
        "# stands in for the worker\n",
    );
    write(&root.join("cupy/model.npz"), "fixture");
    write(&root.join("cupy/tokenizer.json"), "fixture");
    Fixture {
        _dir: dir,
        isolated,
        root,
    }
}

/// Writes a fake worker as the parity script does: a logging prologue, then the body.
fn write_worker(dir: &Path, body: &str) -> (PathBuf, PathBuf) {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join("worker");
    let log = dir.join("log.jsonl");
    fs::write(&log, "").unwrap();
    let prologue = [
        "#!/usr/bin/env node".to_string(),
        "const scenario = {};".to_string(),
        format!(
            "const logPath = {};",
            serde_json::to_string(log.to_str().unwrap()).unwrap()
        ),
        r#"const log = (entry) => require("node:fs").appendFileSync(logPath, JSON.stringify(entry) + "\n");"#
            .to_string(),
    ]
    .join("\n");
    fs::write(&path, format!("{prologue}\n{body}")).unwrap();
    ubume_testkit::make_executable(&path);
    (path, log)
}

fn read_log(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn request(fixture: &Fixture, spec: &Value, python: &Path) -> ProviderChatRequest {
    let native = spec["provider"] == "native";
    let prompt = match spec.get("promptRepeat") {
        Some(repeat) => repeat["text"]
            .as_str()
            .unwrap()
            .repeat(repeat["count"].as_u64().unwrap() as usize),
        None => spec["prompt"].as_str().unwrap().to_string(),
    };
    let mut options =
        serde_json::json!({ "modelRoot": fixture.root(), "python": python.to_str().unwrap() });
    if let Some(Value::Object(extra)) = spec.get("options") {
        for (key, value) in extra {
            options[key] = fixture.substitute(value);
        }
    }
    let runtime = resolve_runtime_config(&default_runtime_config(), platform());
    let mut request = serde_json::json!({
        "prompt": prompt,
        "route": {
            "providerId": if native { "codexa-native" } else { "codexa-cupy" },
            "modelId": spec.get("model").and_then(Value::as_str)
                .unwrap_or(if native { "codexa-934m-balanced" } else { "codexa-250m-cupy" }),
            "backendKind": if native { "codexa-native-pytorch" } else { "codexa-cupy" },
        },
        "runtime": ubume_json::to_value(&runtime).unwrap(),
        "workspaceRoot": fixture.root(),
        "providerConfig": { "codexaNative": options },
    });
    if let Some(history) = spec.get("history") {
        request["conversationHistory"] = history.clone();
    }
    if spec.get("images").is_some_and(|images| images == true) {
        request["imageAttachments"] = serde_json::json!([{
            "path": format!("{}/a.png", fixture.root()),
            "mediaType": "image/png",
            "name": "a.png",
            "bytes": 3,
        }]);
    }
    serde_json::from_value(request).unwrap()
}

fn host_env(fixture: &Fixture, extra: &[(String, String)]) -> Env {
    let mut env = Env::new(platform());
    if let Ok(path) = std::env::var("PATH") {
        env.set("PATH", &path);
    }
    let home = fixture.isolated.join("home");
    env.set("HOME", home.to_str().unwrap());
    env.set(
        "UBUME_DATA_DIR",
        fixture.isolated.join("data").to_str().unwrap(),
    );
    env.set("UBUME_CHANNEL", "local-dev");
    for (key, value) in extra {
        env.set(key, value);
    }
    env
}

fn host(fixture: &Fixture, env: Env) -> Host {
    let home = fixture.isolated.join("home");
    Host::new(platform(), env, home.to_str().unwrap(), &fixture.root())
}

/// The runtimes of one replay: one per distinct environment, created on first use.
struct Runtimes<'a> {
    fixture: &'a Fixture,
    native: BTreeMap<String, Arc<CodexaNativeRuntime>>,
    cupy: BTreeMap<String, Arc<CodexaCupyRuntime>>,
    cupy_env: Value,
}

impl Runtimes<'_> {
    fn runtime(&mut self, spec: &Value) -> Arc<dyn ProviderRuntime> {
        let clock = Arc::new(SystemClock);
        if spec["provider"] == "native" {
            let channel = spec
                .get("channel")
                .and_then(Value::as_str)
                .unwrap_or("local-dev")
                .to_string();
            let fixture = self.fixture;
            let runtime = self.native.entry(channel.clone()).or_insert_with(|| {
                let env = host_env(fixture, &[("UBUME_CHANNEL".to_string(), channel)]);
                Arc::new(CodexaNativeRuntime::new(host(fixture, env), clock))
            });
            return runtime.clone();
        }
        let mut variables = self.cupy_env.as_object().unwrap().clone();
        if let Some(Value::Object(extra)) = spec.get("cupyEnv") {
            for (key, value) in extra {
                variables.insert(key.clone(), value.clone());
            }
        }
        let key = serde_json::to_string(&variables).unwrap();
        let fixture = self.fixture;
        let runtime = self.cupy.entry(key).or_insert_with(|| {
            let pairs: Vec<(String, String)> = variables
                .iter()
                .map(|(key, value)| {
                    let value = value.as_str().unwrap().replace("<ROOT>", &fixture.root());
                    (key.clone(), value)
                })
                .collect();
            // The reference waits three minutes for an answer that never comes (the "crlf"
            // scenario sends a bare carriage return); four seconds show the same message.
            Arc::new(CodexaCupyRuntime::with_timeouts(
                host(fixture, host_env(fixture, &pairs)),
                clock,
                60_000.0,
                4_000.0,
            ))
        });
        runtime.clone()
    }
}

fn start(runtime: &dyn ProviderRuntime, request: ProviderChatRequest, recorder: &Arc<Recorder>) {
    let handlers: SharedRunHandlers = recorder.clone();
    let token = runtime
        .run(request, handlers)
        .expect("the Codexa runtimes run requests themselves");
    recorder.adopt(token);
}

#[test]
fn both_worker_adapters_match_the_reference_scenario_by_scenario() {
    let golden: Value = load_golden("core", "codexa_native_runtime.json");
    let fixture = build_fixture(&golden);
    let (native_worker, native_log) = write_worker(
        &fixture.root.join("native-worker"),
        golden["workers"]["native"].as_str().unwrap(),
    );
    let (_cupy_worker, cupy_log) = write_worker(
        &fixture.root.join("cupy-worker"),
        golden["workers"]["cupy"].as_str().unwrap(),
    );
    let mut runtimes = Runtimes {
        fixture: &fixture,
        native: BTreeMap::new(),
        cupy: BTreeMap::new(),
        cupy_env: golden["cupyEnv"].clone(),
    };

    let runs = golden["runs"].as_array().unwrap();
    let mut recorded: Vec<(String, Arc<Recorder>)> = Vec::new();
    let mut index = 0;
    while index < runs.len() {
        let spec = &runs[index]["spec"];
        let label = spec["label"].as_str().unwrap().to_string();
        let mut group = vec![(label, spec)];
        if let Some(partner) = runs.get(index + 1)
            && partner["spec"].get("concurrentWith").is_some()
        {
            group.push((
                partner["spec"]["label"].as_str().unwrap().to_string(),
                &partner["spec"],
            ));
        }
        index += group.len();
        let mut started = Vec::new();
        for (label, spec) in group {
            let recorder = Recorder::new(
                spec.get("cancelOn")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            );
            let runtime = runtimes.runtime(spec);
            start(
                runtime.as_ref(),
                request(&fixture, spec, &native_worker),
                &recorder,
            );
            started.push((label, recorder));
        }
        for (label, recorder) in &started {
            recorder.wait(label);
        }
        if let Some(pause) = spec.get("pauseAfterMs").and_then(Value::as_u64) {
            std::thread::sleep(Duration::from_millis(pause));
        }
        recorded.extend(started);
    }
    for runtime in runtimes.native.values() {
        assert!(
            runtime.unload(None).wait_timeout(RUN_LIMIT),
            "the last worker never closed"
        );
    }
    std::thread::sleep(Duration::from_millis(100));

    let mut report = Report::default();
    report.check(|| "number of runs".to_string(), recorded.len(), runs.len());
    for ((label, recorder), want) in recorded.iter().zip(runs) {
        report.check(
            || format!("{label}: label"),
            label.as_str(),
            want["spec"]["label"].as_str().unwrap(),
        );
        let got = fixture.normalize(&Value::Array(recorder.events()));
        report.check(|| format!("{label}: reports"), got, norm(&want["events"]));
    }

    let logs = [
        (
            "native worker log",
            read_log(&native_log),
            &golden["nativeLog"],
        ),
        ("CuPy worker log", read_log(&cupy_log), &golden["cupyLog"]),
    ];
    for (what, got, want) in logs {
        let got: Vec<Value> = got.iter().map(|entry| fixture.normalize(entry)).collect();
        let want = want.as_array().unwrap();
        report.check(|| format!("{what}: entries"), got.len(), want.len());
        for (position, (got, want)) in got.iter().zip(want).enumerate() {
            report.check(
                || format!("{what}: entry {position}"),
                got.clone(),
                norm(want),
            );
        }
    }

    let diagnostics_path = fixture
        .isolated
        .join("data/diagnostics/codexa-native.jsonl");
    let diagnostics: Vec<Value> = read_log(&diagnostics_path)
        .into_iter()
        .map(|mut line| {
            let time = line.as_object_mut().unwrap().shift_remove("time").unwrap();
            let time = time.as_str().unwrap();
            assert!(
                time.len() == 24 && time.ends_with('Z') && time.as_bytes()[10] == b'T',
                "diagnostic time {time} is not an ISO timestamp"
            );
            fixture.normalize(&line)
        })
        .collect();
    let want = golden["diagnostics"].as_array().unwrap();
    report.check(
        || "diagnostics: entries".to_string(),
        diagnostics.len(),
        want.len(),
    );
    for (position, (got, want)) in diagnostics.iter().zip(want).enumerate() {
        report.check(
            || format!("diagnostics: line {position}"),
            got.clone(),
            norm(want),
        );
    }
    drop(runtimes);
    report.finish("Codexa worker adapters");
}

// ─── The reference's own tests ───────────────────────────────────────────────────────────

/// The reference test's worker: a Node script in place of the Python bridge, run by Node in
/// place of Python.
const TEST_BRIDGE: &str = r#"const readline = require('node:readline');
const argv = process.argv; const arg = key => argv[argv.indexOf(key)+1];
const model = arg('--model-id'), sha = arg('--expected-checkpoint-sha256'); const protocol = 'codexa-native-jsonl-v2';
const emit = value => console.log(JSON.stringify({protocol,...value}));
emit({type:'ready',model_id:model,checkpoint_sha256:sha,tokenizer_sha256:arg('--expected-tokenizer-sha256'),context_length:2048});
readline.createInterface({input:process.stdin}).on('line', line => { const req = JSON.parse(line); const prompt = req.messages.at(-1).content;
 if(prompt==='hang') return;
 if(prompt==='crash') {process.exit(2); return;}
 if(prompt==='malformed') { console.log('not json'); return; }
 let sequence=0; const event=(type,fields)=>emit({id:req.id,sequence:++sequence,type,...fields});
 event('context',{input_tokens:16,context_length:2048,dropped_turns:0});
 if(prompt==='order') sequence++;
 event('delta',{text:'Hi '});
 setTimeout(()=>{event('delta',{text:'🌍'});event('done',{text:'Hi 🌍',model_id:model,checkpoint_sha256:sha,finish_reason:'stop',termination_cause:'stop_token',generated_tokens:3,input_tokens:16,elapsed_seconds:0.01,first_token_seconds:0.001,tokens_per_second:300});},15);
});"#;

/// Node's absolute path, found on `PATH`.
fn node() -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join("node"))
        .find(|candidate| candidate.is_file())
        .expect("node is on PATH")
        .to_string_lossy()
        .into_owned()
}

/// The reference test's fixture: every checkpoint with its checksum file, a registry with
/// absolute paths, and the bridge.
struct TestFixture {
    _dir: tempfile::TempDir,
    root: String,
    home: String,
}

fn test_fixture() -> TestFixture {
    use ubume_core::provider_runtime::codexa_native_config::{
        CODEXA_MODELS, CODEXA_TOKENIZER_SHA256,
    };
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("model");
    let home = base.join("home");
    fs::create_dir_all(root.join("scripts")).unwrap();
    fs::create_dir_all(&home).unwrap();
    let mut models = serde_json::Map::new();
    for model in &CODEXA_MODELS {
        let path = root.join(format!("{}.pt", model.id));
        fs::write(&path, "fixture").unwrap();
        fs::write(
            format!("{}.sha256", path.display()),
            format!("{}  {}.pt\n", model.sha256, model.id),
        )
        .unwrap();
        models.insert(
            model.id.to_string(),
            serde_json::json!({ "path": path.to_str().unwrap(), "sha256": model.sha256 }),
        );
    }
    let tokenizer = root.join("tokenizer.json");
    fs::write(&tokenizer, "fixture").unwrap();
    let registry = serde_json::json!({
        "format": "codexa-native-registry-v1",
        "tokenizer": tokenizer.to_str().unwrap(),
        "tokenizer_sha256": CODEXA_TOKENIZER_SHA256,
        "models": models,
    });
    fs::write(
        root.join("artifacts.codexa-native.local.json"),
        serde_json::to_string(&registry).unwrap(),
    )
    .unwrap();
    fs::write(root.join("scripts/native_chat_bridge.py"), TEST_BRIDGE).unwrap();
    TestFixture {
        _dir: dir,
        root: root.to_string_lossy().into_owned(),
        home: home.to_string_lossy().into_owned(),
    }
}

impl TestFixture {
    fn env(&self, channel: &str) -> Env {
        let mut env = Env::new(platform());
        if let Ok(path) = std::env::var("PATH") {
            env.set("PATH", &path);
        }
        env.set("HOME", &self.home);
        env.set("UBUME_DATA_DIR", &format!("{}/data", self.home));
        env.set("UBUME_CHANNEL", channel);
        env
    }

    fn host(&self, channel: &str) -> Host {
        Host::new(platform(), self.env(channel), &self.home, &self.root)
    }

    fn config(&self) -> ubume_core::provider_runtime::codexa_native_config::CodexaNativeConfig {
        let mut env = self.env("local-dev");
        env.set("CODEXA_NATIVE_MODEL_ROOT", &self.root);
        env.set("CODEXA_NATIVE_PYTHON", &node());
        let host = Host::new(platform(), env.clone(), &self.home, &self.root);
        ubume_core::provider_runtime::codexa_native::resolve_codexa_native_config(&host, &env, None)
    }

    fn request(&self, model_id: &str, prompt: &str, timeout: Option<u64>) -> ProviderChatRequest {
        let runtime = resolve_runtime_config(&default_runtime_config(), platform());
        let mut options = serde_json::json!({ "modelRoot": self.root, "python": node() });
        if let Some(timeout) = timeout {
            options["generationTimeoutMs"] = timeout.into();
        }
        serde_json::from_value(serde_json::json!({
            "prompt": prompt,
            "route": {
                "providerId": "codexa-native",
                "modelId": model_id,
                "backendKind": "codexa-native-pytorch",
            },
            "runtime": ubume_json::to_value(&runtime).unwrap(),
            "workspaceRoot": self.root,
            "providerConfig": { "codexaNative": options },
        }))
        .unwrap()
    }
}

struct Outcome {
    chunks: Vec<String>,
    model: Option<String>,
    error: String,
    response: String,
    token: CancelToken,
}

/// One run, as the reference test's `run`: optionally canceled 30 ms after it starts.
fn run_once(runtime: &CodexaNativeRuntime, request: ProviderChatRequest, cancel: bool) -> Outcome {
    let recorder = RecordingHandlers::new();
    let handlers: SharedRunHandlers = recorder.clone();
    let token = runtime.run(request, handlers).unwrap();
    if cancel {
        let token = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            token.cancel();
        });
    }
    let stopped = recorder
        .events()
        .into_iter()
        .find_map(|event| match event {
            ProviderEvent::RunControl(control) => Some(control.stopped),
            _ => None,
        })
        .expect("the run reports its control first");
    assert!(stopped.wait_timeout(RUN_LIMIT), "the run never stopped");
    let mut outcome = Outcome {
        chunks: Vec::new(),
        model: None,
        error: String::new(),
        response: String::new(),
        token,
    };
    for event in recorder.events() {
        match event {
            ProviderEvent::AssistantDelta(text) => outcome.chunks.push(text),
            ProviderEvent::GenerationMetadata(metadata) => {
                outcome.model = Some(metadata.model_id.clone())
            }
            ProviderEvent::Response(text) => outcome.response = text,
            ProviderEvent::Error { message, .. } => outcome.error = message,
            _ => {}
        }
    }
    outcome
}

#[test]
fn five_native_variants_are_visible_production_excludes_them() {
    use ubume_core::provider_runtime::codexa_native::discover_codexa_native_models;
    use ubume_core::provider_runtime::codexa_native_config::CODEXA_MODELS;
    use ubume_json::Tri;
    let fixture = test_fixture();
    let config = fixture.config();
    let host = fixture.host("local-dev");
    let dev = discover_codexa_native_models(&host, &config, &fixture.env("local-dev"), false);
    let ids: Vec<&str> = dev
        .models
        .iter()
        .map(|model| model.model_id.as_str())
        .collect();
    let want: Vec<&str> = CODEXA_MODELS.iter().map(|model| model.id).collect();
    assert_eq!(ids, want);
    assert!(dev.models.iter().all(|model| {
        model.available == Tri::Value(true)
            && model
                .capabilities
                .as_ref()
                .is_some_and(|capabilities| capabilities.tools == Some(false))
            && model.context_window == Tri::Value(2048)
    }));
    let published = discover_codexa_native_models(&host, &config, &fixture.env("published"), false);
    assert_eq!(published.models.len(), 0);
}

#[test]
fn missing_models_remain_visible_with_unavailable_status_no_substitution() {
    use ubume_core::provider_runtime::codexa_native::discover_codexa_native_models;
    use ubume_core::provider_runtime::codexa_native_config::CODEXA_MODELS;
    use ubume_json::Tri;
    let fixture = test_fixture();
    let mut config = fixture.config();
    config.checkpoints.shift_remove(CODEXA_MODELS[1].id);
    let host = fixture.host("local-dev");
    let result = discover_codexa_native_models(&host, &config, &fixture.env("local-dev"), false);
    assert_eq!(result.models.len(), CODEXA_MODELS.len());
    assert_eq!(result.models[1].available, Tri::Value(false));
}

#[test]
fn native_managed_transport_streams_switches_cancels_and_recovers_from_broken_protocol() {
    let fixture = test_fixture();
    let runtime = CodexaNativeRuntime::new(fixture.host("local-dev"), Arc::new(SystemClock));
    let balanced = "codexa-934m-balanced";
    let end3 = "codexa-934m-end3";
    let first = run_once(&runtime, fixture.request(balanced, "hello", None), false);
    assert_eq!(first.error, "");
    assert_eq!(first.chunks, ["Hi ", "🌍"]);
    assert_eq!(first.model.as_deref(), Some(balanced));
    assert_eq!(first.response, "Hi 🌍");
    first.token.cancel();
    let switched = run_once(&runtime, fixture.request(end3, "hello", None), false);
    assert_eq!(switched.model.as_deref(), Some(end3));
    for prompt in ["malformed", "order", "crash"] {
        let failed = run_once(&runtime, fixture.request(end3, prompt, None), false);
        assert!(!failed.error.is_empty(), "{prompt}");
        let retry = run_once(&runtime, fixture.request(balanced, "hello", None), false);
        assert_eq!(retry.response, "Hi 🌍");
    }
    let canceled = run_once(&runtime, fixture.request(balanced, "hang", None), true);
    assert_eq!(canceled.response, "");
    assert_eq!(canceled.error, "");
    let last = run_once(&runtime, fixture.request(balanced, "hello", None), false);
    assert_eq!(last.response, "Hi 🌍");
    let unknown = run_once(
        &runtime,
        fixture.request("codexa-unknown", "hello", None),
        false,
    );
    assert!(unknown.error.contains("Select"), "{}", unknown.error);
    assert!(runtime.unload(None).wait_timeout(RUN_LIMIT));
}

#[test]
fn generation_deadline_kills_owned_worker_and_next_request_recovers() {
    let fixture = test_fixture();
    let runtime = CodexaNativeRuntime::new(fixture.host("local-dev"), Arc::new(SystemClock));
    let balanced = "codexa-934m-balanced";
    let result = run_once(
        &runtime,
        fixture.request(balanced, "hang", Some(1000)),
        false,
    );
    assert!(result.error.contains("timed out"), "{}", result.error);
    let next = run_once(&runtime, fixture.request(balanced, "hello", None), false);
    assert_eq!(next.response, "Hi 🌍");
    assert!(runtime.unload(None).wait_timeout(RUN_LIMIT));
}
