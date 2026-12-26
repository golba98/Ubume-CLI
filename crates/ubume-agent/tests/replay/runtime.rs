//! Runs one of the two runtimes through a scenario and records all that can be seen of it: the
//! requests to the model, the messages exchanged with Ubume, the files left behind and the
//! saved sessions.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use ubume_core::Host;
use ubume_core::env::{Env, Platform};
use ubume_core::provider_runtime::local_harness::config::{
    HarnessConfig, build_harness_env, resolve_harness_config,
};
use ubume_core::provider_runtime::local_harness::profile::ensure_harness_home;
use ubume_core::provider_runtime::local_harness::runtime::PROTOCOL_ENV;
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_testkit::LoopbackServer;

use crate::mock_model;
use crate::normal::Normal;
use crate::scenario::{Protocol, Rule, Scenario, Step};

/// How long any single wait may take.
pub const PATIENCE: Duration = Duration::from_secs(40);

/// How many bytes the path of a replay's folder has.
const ROOT_LENGTH: usize = 40;

/// The session every scenario talks to.
pub const SESSION: &str = "11111111-1111-4111-8111-111111111111";

/// Who runs the turns.
pub enum Runtime {
    /// The harness under Node, from this copy of the TypeScript reference.
    Reference(PathBuf),
    Native,
}

/// The folders of one replay.
struct Place {
    _guard: tempfile::TempDir,
    host: Host,
    workspace: String,
    outside: String,
}

impl Place {
    fn new(scenario: &Scenario) -> Place {
        // Every session may write below `/tmp`, so the folders must be somewhere else.
        let parent = if cfg!(unix) {
            PathBuf::from("/var/tmp")
        } else {
            std::env::temp_dir()
        };
        let parent = parent.canonicalize().unwrap();
        // Long texts are cut and tokens are counted with the paths in them, so every machine
        // gets paths of one length.
        let prefix = "ubume-replay-";
        let used = parent.as_os_str().len() + 1 + prefix.len();
        let guard = tempfile::Builder::new()
            .prefix(prefix)
            .rand_bytes(ROOT_LENGTH.saturating_sub(used).max(6))
            .tempdir_in(parent)
            .unwrap();
        let root = guard.path().to_path_buf();
        let folder = |name: &str| {
            let path = root.join(name);
            fs::create_dir_all(&path).unwrap();
            path.to_string_lossy().into_owned()
        };
        let (home, workspace, outside) = (folder("home"), folder("ws"), folder("outside"));
        for (name, content) in &scenario.files {
            let path = Path::new(&workspace).join(name);
            if name.ends_with('/') {
                fs::create_dir_all(path).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, content).unwrap();
            }
        }
        let env = Env::from_pairs(
            Platform::current(),
            [
                ("PATH", std::env::var("PATH").unwrap_or_default()),
                ("HOME", home.clone()),
                ("USERPROFILE", home.clone()),
                ("LANG", "C.UTF-8".into()),
                ("TZ", "UTC".into()),
                ("SHELL", "/bin/bash".into()),
                ("UBUME_DATA_DIR", folder("data")),
            ]
            .map(|(name, value)| (name.to_string(), value)),
        );
        Place {
            host: Host::new(Platform::current(), env, &home, &workspace),
            workspace,
            outside,
            _guard: guard,
        }
    }

    fn fill(&self, text: &str) -> String {
        text.replace("${ws}", &self.workspace)
            .replace("${home}", &self.host.home)
            .replace("${outside}", &self.outside)
    }

    fn fill_value(&self, value: &Value) -> Value {
        serde_json::from_str(&self.fill(&value.to_string())).unwrap()
    }
}

/// The request Ubume would derive the runtime's settings from.
fn chat_request(scenario: &Scenario, workspace: &str, url: &str) -> ProviderChatRequest {
    let (backend, base) = match scenario.protocol {
        Protocol::Openai => ("local-openai-compatible", format!("{url}/v1")),
        Protocol::Anthropic => ("anthropic-api-key", url.to_string()),
    };
    let defaults = ubume_core::config::runtime_config::resolve_runtime_config(
        &ubume_core::config::runtime_config::default_runtime_config(),
        Platform::Linux,
    );
    let mut value = json!({
        "prompt": "",
        "route": { "providerId": "local", "modelId": "fixture", "backendKind": backend },
        "workspaceRoot": workspace,
        "runtime": ubume_json::to_value(&defaults).unwrap(),
        "localConfig": {
            "enabled": true,
            "type": "openai-compatible",
            "baseUrl": base,
            "apiKey": "replay-key",
            "models": { "fixture": {
                "contextLength": scenario.context_window,
                "maxOutputTokens": scenario.max_tokens,
                "supportsStreaming": scenario.streaming,
                "supportsToolCalls": scenario.tools,
                "supportsVision": scenario.vision,
            } },
        },
    });
    let policy = &mut value["runtime"]["policy"];
    policy["sandboxMode"] = scenario.mode.as_str().into();
    policy["approvalPolicy"] = "on-request".into();
    policy["writableRoots"] = json!([]);
    serde_json::from_value(value).unwrap()
}

/// A running child, and the messages it has sent that were not looked at yet.
struct Process {
    child: Child,
    input: ChildStdin,
    messages: Receiver<Value>,
    errors: std::thread::JoinHandle<String>,
}

struct Replay<'a> {
    scenario: &'a Scenario,
    place: Place,
    program: String,
    arguments: Vec<String>,
    env: Env,
    process: Option<Process>,
    calls: u64,
    /// Whether the session has no turn running.
    idle: bool,
    log: Vec<Value>,
    policy: VecDeque<Rule>,
    approvals: VecDeque<Rule>,
    browser: VecDeque<Rule>,
    /// The browser call that is answered once it is cancelled: the question's id and the
    /// call's.
    browsing: Option<(Value, Value)>,
    /// Where the model's answers with `hold` wait.
    gate: Arc<mock_model::Gate>,
}

/// Writes the profile the TypeScript app starts the harness with, as it was recorded from it
/// (`parity/core/local_harness_profile.ts`), for the reference in `folder`.
fn write_profile(home: &str, config: &HarnessConfig, folder: &Path) {
    let golden: Value = ubume_testkit::load_golden("core", "local_harness_profile.json");
    let patch = golden["patches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|patch| {
            patch["supportsVision"] == config.supports_vision
                && patch["reasoning"] == config.reasoning_effort.is_some()
                && patch["protocol"] == config.protocol_id()
                && patch["tools"] == config.tools
        })
        .unwrap();
    let recorded = golden["bridge"].as_str().unwrap();
    let bridge = folder.join("bin/ubume-local-harness-bridge.js");
    let text = patch["patch"]
        .as_str()
        .unwrap()
        .replace(recorded, &bridge.to_string_lossy());
    let profile = Path::new(home).join("profiles/ubume-local");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("cordis.patch.yml"), text).unwrap();
    let manifest = json!({
        "private": true,
        "dsh": { "profile": { "bundles": ["@deepseek-ai/dsh-base"] } },
    });
    fs::write(profile.join("package.json"), manifest.to_string()).unwrap();
}

/// Runs `scenario` and returns its recording, with everything that differs between two runs
/// replaced.
pub fn replay(runtime: &Runtime, scenario: &Scenario) -> Value {
    let place = Place::new(scenario);
    let mut responses = scenario.responses.clone();
    for response in &mut responses {
        response.text = response.text.as_ref().map(|text| place.fill(text));
        for (_, arguments) in response.calls.iter_mut().flatten() {
            *arguments = place.fill_value(arguments);
        }
    }
    let gate = Arc::new(mock_model::Gate::default());
    let server = mock_model::start(scenario.protocol, responses, Arc::clone(&gate));
    let request = chat_request(scenario, &place.workspace, server.url());
    let config = resolve_harness_config(&request, &place.host.env).unwrap();
    let dsh_home = ensure_harness_home(&place.workspace, &place.host).unwrap();
    let mut env = build_harness_env(&request, &config, &dsh_home, &place.host.env);
    let (program, arguments) = match runtime {
        Runtime::Reference(folder) => {
            write_profile(&dsh_home, &config, folder);
            let harness = folder.join("node_modules/@deepseek-ai/dsh");
            let manifest = fs::read_to_string(harness.join("package.json")).unwrap();
            let manifest: Value = serde_json::from_str(&manifest).unwrap();
            let start = harness.join(manifest["bin"]["dsh"].as_str().unwrap());
            (
                "node".to_string(),
                vec![
                    start.to_string_lossy().into_owned(),
                    "--profile".to_string(),
                    "ubume-local".to_string(),
                ],
            )
        }
        Runtime::Native => {
            env.set(PROTOCOL_ENV, config.protocol_id());
            (env!("CARGO_BIN_EXE_ubume-agent").to_string(), Vec::new())
        }
    };
    let mut replay = Replay {
        scenario,
        place,
        program,
        arguments,
        env,
        process: None,
        calls: 0,
        idle: true,
        log: Vec::new(),
        policy: scenario.policy.clone().into(),
        approvals: scenario.approvals.clone().into(),
        browser: scenario.browser_answers.clone().into(),
        browsing: None,
        gate,
    };
    replay.start();
    for step in &scenario.steps {
        replay.step(step);
    }
    replay.stop();
    replay.recording(&server, &dsh_home)
}

impl Replay<'_> {
    fn start(&mut self) {
        let mut child = Command::new(&self.program)
            .args(&self.arguments)
            .current_dir(&self.place.workspace)
            .env_clear()
            .envs(self.env.iter())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        let (sender, messages) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let message = serde_json::from_str(&line)
                    .unwrap_or_else(|_| json!({ "method": "not JSON", "params": line }));
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let mut errors = child.stderr.take().unwrap();
        self.process = Some(Process {
            input: child.stdin.take().unwrap(),
            messages,
            errors: std::thread::spawn(move || {
                let mut text = String::new();
                let _ = errors.read_to_string(&mut text);
                text
            }),
            child,
        });
        let browser = if self.scenario.browser {
            json!({ "status": "available" })
        } else {
            json!({ "status": "unavailable", "reason": "replay" })
        };
        let parameters = json!({
            "cwd": self.place.workspace,
            "provider": "ubume-local",
            "model": "fixture",
            "maxTokens": self.scenario.max_tokens,
            "browserCapability": browser,
            "supportsVision": self.scenario.vision,
        });
        self.call("initialize", &parameters);
    }

    /// Asks the runtime to end and records how it did.
    fn stop(&mut self) {
        self.call("shutdown", &json!({}));
        let mut process = self.process.take().unwrap();
        drop(process.input);
        let started = Instant::now();
        let status = loop {
            if let Some(status) = process.child.try_wait().unwrap() {
                break status;
            }
            assert!(started.elapsed() < PATIENCE, "the runtime does not end");
            std::thread::sleep(Duration::from_millis(10));
        };
        self.log.push(json!({ "exit": status.code() }));
    }

    fn step(&mut self, step: &Step) {
        match step {
            Step::Open { resume } => self.call(
                "session/open",
                &json!({ "sessionId": SESSION, "resume": resume }),
            ),
            Step::Prompt(text) => {
                self.prompt(text);
                self.wait_for("the end of the turn", |replay, _| replay.idle);
            }
            Step::Cancel { prompt, on, after } => {
                self.prompt(prompt);
                self.wait_for(on, |_, message| {
                    message["params"]["event"]["type"] == on.as_str()
                });
                self.pass(Duration::from_millis(*after));
                self.call("session/cancel", &json!({ "sessionId": SESSION }));
                self.wait_for("the end of the turn", |replay, _| replay.idle);
            }
            Step::Call(method, parameters) => {
                let parameters = self.place.fill_value(parameters);
                self.call(method, &parameters);
            }
            Step::Asked => {
                self.gate.wait_until_asked();
                // The runtime tells of a request before it sends it, so the message is here or
                // on its way.
                self.wait_for("word of the request to the model", |replay, _| {
                    let last = replay.log.iter().rev().find_map(|entry| {
                        (entry["tells"] == "harness.inference").then(|| &entry["with"]["phase"])
                    });
                    last.is_some_and(|phase| phase == "start")
                });
            }
            Step::Answer => {
                self.gate.release();
                self.wait_for("the end of the turn", |replay, _| replay.idle);
            }
            Step::Restart => {
                self.stop();
                self.start();
            }
            Step::Wait(milliseconds) => self.pass(Duration::from_millis(*milliseconds)),
        }
    }

    fn prompt(&mut self, text: &str) {
        self.idle = false;
        let text = self.place.fill(text);
        self.call(
            "session/prompt",
            &json!({ "sessionId": SESSION, "content": text }),
        );
        // A refused prompt starts no turn whose end could be waited for.
        self.idle |= self
            .log
            .last()
            .is_some_and(|last| last.get("error").is_some());
    }

    fn send(&mut self, message: &Value) {
        let process = self.process.as_mut().unwrap();
        writeln!(process.input, "{message}")
            .and_then(|()| process.input.flush())
            .unwrap_or_else(|error| panic!("the runtime does not listen: {error}"));
    }

    /// Calls a method and waits for its result.
    fn call(&mut self, method: &str, parameters: &Value) {
        self.calls += 1;
        let id = format!("replay-{}", self.calls);
        self.log
            .push(json!({ "calls": method, "with": parameters }));
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": parameters }));
        self.wait_for(method, |_, message| message["id"] == id.as_str());
    }

    /// Lets time pass while the runtime's messages are recorded and answered.
    fn pass(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if let Ok(message) = self.process.as_ref().unwrap().messages.recv_timeout(left) {
                self.take(&message);
            }
        }
    }

    /// Records and answers messages until `done` holds, which is asked before the first one
    /// too, with no message.
    fn wait_for(&mut self, what: &str, done: impl Fn(&Self, &Value) -> bool) {
        let end = Instant::now() + PATIENCE;
        let mut last = Value::Null;
        while !done(self, &last) {
            let left = end.saturating_duration_since(Instant::now());
            match self.process.as_ref().unwrap().messages.recv_timeout(left) {
                Ok(message) => {
                    self.take(&message);
                    last = message;
                }
                Err(problem) => self.fail(&format!("no {what}: {problem}")),
            }
        }
    }

    fn fail(&mut self, problem: &str) -> ! {
        let mut process = self.process.take().unwrap();
        let _ = process.child.kill();
        let _ = process.child.wait();
        let errors = process.errors.join().unwrap_or_default();
        let last: Vec<String> = self
            .log
            .iter()
            .rev()
            .take(12)
            .map(Value::to_string)
            .collect();
        panic!(
            "{problem}\nthe last messages, newest first:\n{}\nstandard error:\n{errors}",
            last.join("\n")
        );
    }

    fn take(&mut self, message: &Value) {
        let Some(method) = message["method"].as_str() else {
            let mut entry = Map::new();
            for key in ["result", "error"] {
                if let Some(value) = message.get(key) {
                    entry.insert(key.into(), value.clone());
                }
            }
            self.log.push(Value::Object(entry));
            return;
        };
        let parameters = &message["params"];
        let Some(id) = message.get("id") else {
            // How much memory is used, and when it is told, never repeats.
            if method != "harness.memory" {
                self.log
                    .push(json!({ "tells": method, "with": parameters }));
            }
            if method == "browser.cancel" {
                let (id, call) = self.browsing.take().expect("a browser call to cancel");
                assert_eq!(parameters["callId"], call);
                let error = json!({ "code": "ABORTED", "message": "Browser action cancelled." });
                let answer = json!({ "ok": false, "error": error });
                self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": answer }));
            }
            if method == "session.status" && parameters["sessionId"] == SESSION {
                self.idle = parameters["status"] == "idle";
            }
            return;
        };
        let (rules, otherwise) = match method {
            "tool/policy" => (&self.policy, json!({ "kind": "allow" })),
            "browser/execute" => (
                &self.browser,
                json!({ "ok": true, "value": { "summary": "Browser done." } }),
            ),
            _ => (&self.approvals, json!({ "outcome": "allowed-once" })),
        };
        let text = parameters.to_string();
        let answer = rules
            .iter()
            .find(|rule| {
                rule.tool
                    .as_ref()
                    .is_none_or(|tool| parameters["tool"] == tool.as_str())
                    && rule
                        .contains
                        .as_ref()
                        .is_none_or(|part| text.contains(part))
            })
            .map_or(otherwise, |rule| rule.answer.clone());
        self.log
            .push(json!({ "asks": method, "with": parameters, "gets": answer }));
        if answer.is_null() {
            self.browsing = Some((id.clone(), parameters["callId"].clone()));
            return;
        }
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": answer }));
    }

    fn recording(self, server: &LoopbackServer, dsh_home: &str) -> Value {
        let mut requests: Vec<Value> = server.requests().iter().map(mock_model::record).collect();
        let mut messages = self.log;
        let mut children = Vec::new();
        if self.scenario.parallel {
            let of_child = |message: &Value| {
                let session = message["with"]["sessionId"].as_str();
                session.is_some_and(|session| session != SESSION)
            };
            (children, messages) = messages.into_iter().partition(of_child);
            // By conversation: each is known by the first thing the person or the parent said.
            let opening = |request: &Value| {
                let said = request["body"]["messages"].as_array().into_iter().flatten();
                let mut said = said.filter(|message| message["role"] == "user");
                said.next().cloned()
            };
            let mut order = Vec::new();
            for request in &requests {
                let opening = opening(request);
                if !order.contains(&opening) {
                    order.push(opening);
                }
            }
            requests.sort_by_key(|request| {
                let opening = opening(request);
                order.iter().position(|known| *known == opening)
            });
        }
        let mut files = BTreeMap::new();
        read_folder(Path::new(&self.place.workspace), "", &mut files);
        let mut outside = BTreeMap::new();
        read_folder(Path::new(&self.place.outside), "", &mut outside);
        let mut sessions: Vec<Vec<Value>> = Vec::new();
        read_sessions(&Path::new(dsh_home).join("sessions"), &mut sessions);
        // The session of the scenario first, then its children as they were started.
        sessions.sort_by_key(|events| {
            let header = &events[0];
            (header["id"] != SESSION, header["createdAt"].as_u64())
        });
        let mut recording = json!({
            "messages": messages,
            "requests": requests,
            "files": files,
            "outside": outside,
            "sessions": sessions,
        });
        if self.scenario.parallel {
            recording["children"] = children.into();
        }
        let normal = Normal::new(&[
            (dsh_home, "${dsh}"),
            (&self.place.workspace, "${ws}"),
            (&self.place.outside, "${outside}"),
            (&self.place.host.home, "${home}"),
        ]);
        normal.apply(recording)
    }
}

/// Every file below `folder` by its name, with its text.
fn read_folder(folder: &Path, prefix: &str, files: &mut BTreeMap<String, String>) {
    for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            files.insert(format!("{name}/"), String::new());
            read_folder(&entry.path(), &format!("{name}/"), files);
        } else if kind.is_symlink() {
            let target = fs::read_link(entry.path()).unwrap();
            files.insert(name, format!("-> {}", target.display()));
        } else {
            let content = fs::read(entry.path()).unwrap();
            files.insert(name, String::from_utf8_lossy(&content).into_owned());
        }
    }
}

/// The entries of every session log below `folder`.
fn read_sessions(folder: &Path, sessions: &mut Vec<Vec<Value>>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            read_sessions(&path, sessions);
        } else if path
            .file_name()
            .is_some_and(|name| name == "session.jsonl.zstd")
        {
            let text = zstd::decode_all(fs::File::open(&path).unwrap()).unwrap();
            let text = String::from_utf8(text).unwrap();
            let entries = text.lines().map(|line| serde_json::from_str(line).unwrap());
            sessions.push(entries.collect());
        }
    }
}
