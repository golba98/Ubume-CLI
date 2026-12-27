//! Replays whole Vibe runs against the reference (`parity/core/vibe_launch.ts`): the same
//! Node stand-ins for `vibe` and `vibe-acp` are started through the real process runner, and
//! every attempt's arguments, working folder, standard input and environment changes, and
//! every report the run made, are compared.

#![cfg(unix)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::trust_store::set_project_trust;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::provider_runtime::mistral_vibe::{MistralVibeDeps, run_mistral_vibe};
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_core::providers::types::{
    ProviderEvent, RunHandlers, ToolApprovalDecision, ToolApprovalRequest, ToolApprovalResult,
};
use ubume_json::{Value, json};
use ubume_testkit::{FakeExecutable, Report, load_golden};

/// Records reports in the reference's shape and approves every prompt once.
#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<Value>>,
    stopped: Mutex<Option<Latch>>,
}

/// The activity as the reference reports it: no golden knows the row details.
fn recorded_tool(mut activity: ubume_core::session::types::RunToolActivity) -> Value {
    *activity.details = Default::default();
    serde_json::to_value(&activity).unwrap()
}

impl RunHandlers for Recorder {
    fn event(&self, event: ProviderEvent) {
        let entry = match event {
            ProviderEvent::RunControl(control) => {
                *self.stopped.lock().unwrap() = Some(control.stopped);
                return;
            }
            ProviderEvent::Progress(update) => json!(["progress", update]),
            ProviderEvent::ToolActivity(activity) => json!(["tool", recorded_tool(activity)]),
            ProviderEvent::AssistantDelta(delta) => json!(["delta", delta]),
            ProviderEvent::FinalAnswerObserved(text) => json!(["final", text]),
            ProviderEvent::NativeSession(session) => json!(["native", session]),
            ProviderEvent::Response(text) => json!(["response", text]),
            ProviderEvent::Error {
                message,
                raw_output,
                failure,
            } => json!(["error", { "message": message, "raw": raw_output, "failure": failure }]),
            _ => return,
        };
        self.events.lock().unwrap().push(entry);
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        let mut value = serde_json::to_value(&request).unwrap();
        value.as_object_mut().unwrap().remove("requestId");
        self.events.lock().unwrap().push(json!(["approval", value]));
        ToolApprovalResult::Decision(ToolApprovalDecision::AllowOnce)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    name: String,
    request: Value,
    base_env: indexmap::IndexMap<String, String>,
    headless: Value,
    acp: Option<Value>,
    session: Option<String>,
    trusted: bool,
    launches: Vec<Value>,
    events: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    headless_body: String,
    acp_body: String,
    scenarios: Vec<Scenario>,
}

/// Every number as a double and every tool time as zero, as the reference golden holds them.
fn normalize(value: &Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(normalize).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| {
                    let value = if (key == "startedAt" || key == "completedAt") && value.is_number()
                    {
                        json!(0.0)
                    } else {
                        normalize(value)
                    };
                    (key.clone(), value)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn replace_all(value: &Value, pairs: &[(&str, &str)]) -> Value {
    let mut text = serde_json::to_string(value).unwrap();
    for (from, to) in pairs {
        let from = serde_json::to_string(from).unwrap();
        let to = serde_json::to_string(to).unwrap();
        text = text.replace(&from[1..from.len() - 1], &to[1..to.len() - 1]);
    }
    serde_json::from_str(&text).unwrap()
}

/// What a launch added to or removed from the environment it was given.
fn env_diff(child: &Value, base: &Env) -> Value {
    let child = child.as_object().unwrap();
    let mut added = serde_json::Map::new();
    for (key, value) in child {
        if key.starts_with("__CF") {
            continue;
        }
        if base.get(key) != value.as_str() {
            added.insert(key.clone(), value.clone());
        }
    }
    let mut removed: Vec<String> = base
        .iter()
        .filter(|(key, _)| !child.contains_key(*key))
        .map(|(key, _)| key.to_string())
        .collect();
    removed.sort();
    json!({ "added": added, "removed": removed })
}

fn runtime_for(mode: &Value) -> Value {
    let mut runtime = ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::current(),
    ))
    .unwrap();
    runtime["mode"] = mode.clone();
    runtime
}

#[test]
fn runs_match_the_reference() {
    let golden: Golden = load_golden("core", "vibe_launch.json");
    let mut report = Report::default();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    for (index, scenario) in golden.scenarios.iter().enumerate() {
        let ws = scratch.join(format!("ws-{index}"));
        let vibe_home = scratch.join(format!("vibe-home-{index}"));
        let home = scratch.join("home");
        for dir in [&ws, &vibe_home, &home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let ws = ws.to_string_lossy().into_owned();
        let vibe_home = vibe_home.to_string_lossy().into_owned();
        let home = home.to_string_lossy().into_owned();
        let headless = FakeExecutable::new("vibe", &golden.headless_body, &scenario.headless);
        let acp = FakeExecutable::new(
            "vibe-acp",
            &golden.acp_body,
            scenario.acp.as_ref().unwrap_or(&json!({})),
        );
        let acp_path = acp.path().to_string_lossy().into_owned();
        let mut env = Env::new(Platform::current());
        env.set("PATH", &std::env::var("PATH").unwrap_or_default());
        env.set("HOME", &home);
        env.set("VIBE_HOME", &vibe_home);
        if scenario.acp.is_some() {
            env.set("VIBE_ACP_EXECUTABLE", &acp_path);
        }
        for (key, value) in &scenario.base_env {
            env.set(key, value);
        }
        let mut request = replace_all(&scenario.request, &[("<ws>", &ws)]);
        request["runtime"] = runtime_for(&scenario.request["runtime"]["mode"]);
        let request: ProviderChatRequest = serde_json::from_value(request).unwrap();

        let host = Host::new(Platform::current(), env.clone(), &home, &ws);
        if scenario.trusted {
            set_project_trust(&host, &ws, true);
        }
        let recorder = Arc::new(Recorder::default());
        let executable = headless.path().to_string_lossy().into_owned();
        let session = scenario.session.clone();
        let deps = MistralVibeDeps {
            resolve_executable: Some(Arc::new(move |_cwd: &str| Ok(Some(executable.clone())))),
            find_session: Some(Arc::new(move |_options, _host| session.clone())),
            ..MistralVibeDeps::new(host)
        };
        let _cancel = run_mistral_vibe(request, recorder.clone(), deps);
        let stopped = recorder
            .stopped
            .lock()
            .unwrap()
            .clone()
            .expect("run control");
        assert!(
            stopped.wait_timeout(Duration::from_secs(30)),
            "{}: the run did not stop",
            scenario.name
        );

        let mut launches = Vec::new();
        for entry in headless.read_log().into_iter().chain(acp.read_log()) {
            let mut entry = entry;
            if let Some(child_env) = entry.get("env").cloned() {
                entry["env"] = env_diff(&child_env, &env);
            }
            launches.push(replace_all(
                &entry,
                &[
                    (&acp_path, "<acp>"),
                    (&vibe_home, "<vibe-home>"),
                    (&home, "<home>"),
                    (&ws, "<ws>"),
                ],
            ));
        }
        report.check(
            || format!("{} launches", scenario.name),
            normalize(&Value::Array(launches)),
            normalize(&Value::Array(scenario.launches.clone())),
        );
        let events = Value::Array(recorder.events.lock().unwrap().clone());
        let events = replace_all(&events, &[(&ws, "<ws>")]);
        for secret in ["sk-live-secret", "sk-route-secret"] {
            assert!(
                !events.to_string().contains(secret),
                "{}: a credential reached a report",
                scenario.name
            );
        }
        report.check(
            || format!("{} events", scenario.name),
            normalize(&events),
            normalize(&Value::Array(scenario.events.clone())),
        );
    }
    report.finish("vibe_launch");
}
