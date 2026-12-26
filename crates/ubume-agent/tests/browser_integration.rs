//! Everything together, without Node: Ubume's side starts this program as the local runtime
//! and as the browser worker, and a scripted model works in a real Chromium. The reference's
//! `browserIntegration.test.ts`.

#![cfg(unix)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::provider_runtime::local_harness::runtime::{
    LocalHarnessProcess, LocalHarnessRunner,
};
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_core::providers::types::{
    ProviderEvent, RecordingHandlers, ToolApprovalDecision, ToolApprovalResult,
};
use ubume_core::{CancelToken, Host};
use ubume_testkit::{LoopbackRequest, LoopbackResponse, LoopbackServer};

const PAGE: &str = r##"<!doctype html><html><head><title>Ubume browser fixture</title></head><body>
<h1>Browser fixture</h1><button onclick="document.querySelector('#result').textContent='Clicked'">Click me</button>
<form onsubmit="event.preventDefault();document.querySelector('#result').textContent='Submitted '+document.querySelector('#email').value">
<label for="email">Email</label><input id="email" aria-label="Email"><label for="password">Password</label><input id="password" type="password" aria-label="Password">
<button type="submit">Submit</button></form><p id="result">Ready</p></body></html>"##;

const TOOLS: [&str; 18] = [
    "browser_open",
    "browser_inspect",
    "browser_click",
    "browser_type",
    "browser_press",
    "browser_select",
    "browser_scroll",
    "browser_back",
    "browser_forward",
    "browser_reload",
    "browser_screenshot",
    "browser_wait",
    "browser_close",
    "browser_navigate",
    "bash",
    "read",
    "write",
    "edit",
];

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn said(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().map(said).collect(),
        _ => content["text"].as_str().unwrap_or_default().to_string(),
    }
}

/// The scripted model. It checks what it is told as it goes on; a failed check panics, which
/// ends its answer and with it the test.
struct Model {
    site: String,
    vision: bool,
    step: usize,
}

enum Turn {
    Calls(Vec<(&'static str, Value)>),
    Says(&'static str),
}

impl Model {
    fn turn(&mut self, body: &Value) -> Turn {
        let offered: Vec<_> = body["tools"].as_array().unwrap().iter().collect();
        for name in TOOLS {
            let is = |tool: &&&Value| tool["function"]["name"] == name;
            assert!(offered.iter().any(|tool| is(&tool)), "{name} is missing");
        }
        let messages = body["messages"].as_array().unwrap();
        let last = messages.iter().rfind(|message| message["role"] == "tool");
        // The harness appends a picture's handle after the result.
        let state = last.map_or(Value::Null, |last| {
            let said = said(&last["content"]);
            serde_json::from_str(said.lines().next().unwrap()).unwrap()
        });
        if self.step > 0 && self.step != 6 {
            let id = last.unwrap()["tool_call_id"].as_str().unwrap();
            assert!(id.starts_with("browser-call-"), "{id}");
        }
        let element = |name: &str| {
            let elements = state["elements"].as_array().unwrap();
            let found = elements.iter().find(|element| element["name"] == name);
            found.unwrap()["element"].clone()
        };
        let shows = |text: &str| state["visibleText"].as_str().unwrap().contains(text);
        let step = self.step;
        self.step += 1;
        match step {
            0 => {
                let open = json!({ "url": self.site, "mode": "headless" });
                Turn::Calls(vec![("browser_open", open)])
            }
            1 => {
                assert_eq!(state["page"]["title"], "Ubume browser fixture");
                Turn::Calls(vec![("browser_inspect", json!({}))])
            }
            2 => Turn::Calls(vec![(
                "browser_click",
                json!({ "element": element("Click me") }),
            )]),
            3 => {
                assert!(shows("Clicked"), "{state}");
                let typed = json!({ "element": element("Email"), "text": "local-browser-test" });
                Turn::Calls(vec![
                    ("browser_type", typed),
                    ("browser_press", json!({ "key": "Enter" })),
                ])
            }
            4 => {
                assert!(shows("Submitted local-browser-test"), "{state}");
                Turn::Says("Browser turn one complete")
            }
            // A second turn finds the same browser and page.
            5 => Turn::Calls(vec![("browser_inspect", json!({}))]),
            6 => {
                assert!(shows("Submitted local-browser-test"), "{state}");
                Turn::Calls(vec![("browser_screenshot", json!({}))])
            }
            7 => {
                assert_eq!(body.to_string().contains("\"image_url\""), self.vision);
                assert_eq!(state["image"]["mediaType"], "image/png");
                assert_eq!(state["image"]["name"], "browser-screenshot.png");
                let picture = std::fs::read(state["artifactPath"].as_str().unwrap()).unwrap();
                assert!(picture.starts_with(b"\x89PNG"));
                assert_eq!(state["image"]["bytes"], picture.len());
                Turn::Calls(vec![("browser_close", json!({}))])
            }
            8 => {
                assert!(state["summary"].as_str().unwrap().contains("closed"));
                Turn::Says("Browser flow complete")
            }
            9 => Turn::Calls(vec![("browser_open", json!({ "url": self.site }))]),
            10 => {
                assert!(shows("Ready"), "{state}");
                assert!(!shows("Submitted"), "{state}");
                Turn::Says("Browser durable resume complete")
            }
            _ => panic!("an unexpected request"),
        }
    }

    fn answer(&mut self, request: &LoopbackRequest) -> LoopbackResponse {
        let turn = self.turn(&request.json());
        let piece = |delta: Value, finish: Value| json!({ "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] });
        let mut pieces = vec![piece(
            json!({ "role": "assistant", "reasoning_content": "Inspecting." }),
            Value::Null,
        )];
        let finish = match turn {
            Turn::Says(text) => {
                pieces.push(piece(json!({ "content": text }), Value::Null));
                "stop"
            }
            Turn::Calls(calls) => {
                for (index, (name, arguments)) in calls.into_iter().enumerate() {
                    let arguments = arguments.to_string();
                    let (first, second) = arguments.split_at(arguments.len() / 2);
                    let call = json!({
                        "index": index,
                        "id": format!("browser-call-{}-{index}", self.step),
                        "type": "function",
                        "function": { "name": name, "arguments": first },
                    });
                    pieces.push(piece(json!({ "tool_calls": [call] }), Value::Null));
                    let rest = json!({ "index": index, "function": { "arguments": second } });
                    pieces.push(piece(json!({ "tool_calls": [rest] }), Value::Null));
                }
                "tool_calls"
            }
        };
        pieces.push(piece(json!({}), finish.into()));
        let mut frames: Vec<_> = pieces
            .iter()
            .map(|piece| format!("data: {piece}\n\n"))
            .collect();
        frames.push("data: [DONE]\n\n".into());
        LoopbackResponse::stream("text/event-stream", frames, Duration::ZERO)
    }
}

fn a_model_works_in_a_browser(vision: bool) {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let guard = tempfile::Builder::new()
        .prefix("ubume-browser-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let root = guard.path().canonicalize().unwrap();
    let folder = |name: &str| {
        let path = root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        text(&path)
    };
    let site = LoopbackServer::start(|_| {
        LoopbackResponse::status(200)
            .header("content-type", "text/html")
            .body(PAGE)
    });
    let model = Arc::new(Mutex::new(Model {
        site: site.url().to_string(),
        vision,
        step: 0,
    }));
    let scripted = Arc::clone(&model);
    let server = LoopbackServer::start(move |request| scripted.lock().unwrap().answer(request));
    let (home, workspace) = (folder("home"), folder("workspace"));
    let env = Env::from_pairs(
        Platform::current(),
        [
            // Neither Node nor anything else is there.
            ("PATH", folder("empty")),
            ("HOME", home.clone()),
            ("UBUME_DATA_DIR", folder("data")),
            (
                "UBUME_RELAUNCH_EXECUTABLE",
                env!("CARGO_BIN_EXE_ubume-agent").to_string(),
            ),
            ("UBUME_BROWSER_MODE", "headless".to_string()),
            ("UBUME_BROWSER_EXECUTABLE_PATH", text(&chromium)),
        ]
        .map(|(name, value)| (name.to_string(), value)),
    );
    let host = Host::new(Platform::current(), env, &home, &workspace);
    let process = LocalHarnessProcess::new(host);
    let handlers = RecordingHandlers::new();
    let once = || ToolApprovalResult::Decision(ToolApprovalDecision::AllowOnce);
    handlers.answer_with([once(), once(), once()]);
    let defaults = resolve_runtime_config(&default_runtime_config(), Platform::current());
    let mut request = json!({
        "prompt": "Test the local app",
        "route": {
            "providerId": "local",
            "modelId": "fixture",
            "backendKind": "local-openai-compatible",
        },
        "workspaceRoot": workspace,
        "runtime": ubume_json::to_value(&defaults).unwrap(),
        "localConfig": {
            "enabled": true,
            "type": "openai-compatible",
            "baseUrl": format!("{}/v1", server.url()),
            "models": { "fixture": {
                "supportsToolCalls": true,
                "supportsVision": vision,
                "contextLength": 65_536,
                "maxOutputTokens": 4096,
            } },
        },
    });
    let policy = &mut request["runtime"]["policy"];
    policy["sandboxMode"] = "workspace-write".into();
    policy["approvalPolicy"] = "on-request".into();
    policy["writableRoots"] = json!([]);
    let session = || {
        let saved = handlers
            .events()
            .into_iter()
            .rev()
            .find_map(|event| match event {
                ProviderEvent::LocalHarnessSession { session, .. } => Some(session),
                _ => None,
            });
        serde_json::to_value(saved.flatten().unwrap()).unwrap()
    };
    let run = |request: &Value| {
        let request: ProviderChatRequest = serde_json::from_value(request.clone()).unwrap();
        let answer = process.run(request, handlers.clone(), &CancelToken::new());
        answer.map_err(|error| error.message).unwrap()
    };
    assert_eq!(run(&request), "Browser turn one complete");
    let first = session();
    let mut history = vec![
        json!({ "role": "user", "content": request["prompt"] }),
        json!({ "role": "assistant", "content": "Browser turn one complete" }),
    ];
    request["prompt"] = "Inspect the same page, take a screenshot, and close".into();
    request["localHarnessSession"] = first.clone();
    request["conversationHistory"] = history.clone().into();
    assert_eq!(run(&request), "Browser flow complete");
    assert_eq!(session()["sessionId"], first["sessionId"]);
    let asked = handlers.approval_requests();
    assert_eq!(asked.len(), 3);
    assert!(asked.iter().all(|asked| asked.allow_for_run == Some(false)));
    let activities: Vec<_> = handlers
        .events()
        .into_iter()
        .filter(|event| matches!(event, ProviderEvent::ToolActivity(_)))
        .map(|event| format!("{event:?}"))
        .collect();
    assert!(activities.iter().any(|shown| shown.contains("\"Browser  ")));
    assert!(
        !activities
            .iter()
            .any(|shown| shown.contains("local-browser-test"))
    );

    // Started again, the session goes on; its browser is a new one.
    process.shutdown();
    history.push(json!({ "role": "user", "content": request["prompt"] }));
    history.push(json!({ "role": "assistant", "content": "Browser flow complete" }));
    request["prompt"] = "Open a fresh browser after resume".into();
    request["localHarnessSession"] = session();
    request["conversationHistory"] = history.into();
    assert_eq!(run(&request), "Browser durable resume complete");
    assert_eq!(session()["sessionId"], first["sessionId"]);
    assert_eq!(model.lock().unwrap().step, 11);
    process.shutdown();
}

#[test]
fn a_model_that_sees_works_in_a_browser_without_node() {
    a_model_works_in_a_browser(true);
}

#[test]
fn a_model_that_reads_only_text_works_in_a_browser_without_node() {
    a_model_works_in_a_browser(false);
}
