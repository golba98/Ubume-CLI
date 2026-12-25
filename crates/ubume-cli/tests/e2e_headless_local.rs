//! `src/headless/localHarnessExec.test.ts`, run against the built `ubume` binary: real
//! file tools and a loopback server standing in for the model. The binary is on its own, with
//! neither Node nor Bun on the search path. No provider tool or credential is involved, and no
//! browser starts.
//!
//! The reference's cases: `real_local_cli_sse_...` and `real_local_cli_json_...` (one case run
//! for both response styles), `anthropic_api_opt_in_agent_...` and
//! `real_local_cli_automatically_answers_hi_for_a_model_advertising_no_tools`.

#![cfg(unix)]

mod e2e_headless;

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use e2e_headless::{Finished, Sandbox};
use ubume_json::{Value, json};
use ubume_testkit::{LoopbackRequest, LoopbackResponse, LoopbackServer};

fn text_of(response: &Finished) -> String {
    response.streams()
}

/// Settings of the workspace, written where the application reads them.
fn write_providers(sandbox: &Sandbox, settings: &Value) {
    fs::write(sandbox.providers_file(), ubume_json::stringify(settings))
        .expect("settings are written");
}

/// The binary alone, with neither Node nor Bun to be found.
fn sandbox_for_local(server: &LoopbackServer, base_url: bool) -> Sandbox {
    let mut sandbox = Sandbox::new();
    sandbox.install_without_node();
    if base_url {
        sandbox
            .env
            .set("UBUME_LOCAL_BASE_URL", &format!("{}/v1", server.url()));
    }
    sandbox.env.set("UBUME_BROWSER_ENABLED", "0");
    sandbox
}

#[derive(Default)]
struct Script {
    turn: usize,
    saw_result: bool,
    problems: Vec<String>,
}

fn tool_steps() -> Vec<Vec<(&'static str, Value)>> {
    let command =
        "if command -v node || command -v bun; then exit 1; fi; printf executed > command.txt";
    vec![
        vec![(
            "write",
            json!({ "file_path": "note.txt", "content": "before\n" }),
        )],
        vec![("read", json!({ "file_path": "note.txt" }))],
        vec![(
            "edit",
            json!({ "file_path": "note.txt", "old_string": "before", "new_string": "after" }),
        )],
        vec![(
            "bash",
            json!({
                "command": command,
                "description": "Record command execution"
            }),
        )],
        vec![],
    ]
}

fn models_answer(request: &LoopbackRequest, key: &str, tools: bool) -> Option<LoopbackResponse> {
    if !request.path.ends_with("/models") {
        return None;
    }
    Some(if request.path.starts_with("/api/v1/") {
        LoopbackResponse::json(
            200,
            &json!({ "models": [{
                "type": "llm",
                "key": key,
                "capabilities": { "trained_for_tool_use": tools },
                "loaded_instances": [{ "id": key, "config": { "context_length": 32768 } }]
            }] }),
        )
    } else {
        LoopbackResponse::json(200, &json!({ "data": [{ "id": key }] }))
    })
}

fn local_answer(
    script: &Mutex<Script>,
    request: &LoopbackRequest,
    streaming: bool,
) -> LoopbackResponse {
    if let Some(models) = models_answer(request, "fixture", true) {
        return models;
    }
    let body = request.json();
    let mut script = script
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if body["stream"] != Value::Bool(streaming) {
        script
            .problems
            .push(format!("stream was {} not {streaming}", body["stream"]));
    }
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    script.saw_result |= messages.iter().any(|message| {
        message["role"] == "tool"
            && message["tool_call_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("call-"))
    });
    let step = script.turn;
    script.turn += 1;
    let turn = script.turn;
    let steps = tool_steps();
    let calls: Vec<Value> = steps
        .get(step)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(index, (name, args))| {
            json!({
                "id": format!("call-{turn}-{index}"),
                "type": "function",
                "function": { "name": name, "arguments": ubume_json::stringify(args) }
            })
        })
        .collect();
    let text = calls.is_empty().then_some("Actual tools finished");
    if !streaming {
        return LoopbackResponse::json(
            200,
            &json!({
                "choices": [{
                    "message": { "role": "assistant", "content": text, "tool_calls": calls },
                    "finish_reason": if calls.is_empty() { "stop" } else { "tool_calls" }
                }],
                "usage": { "prompt_tokens": 100, "completion_tokens": 20 }
            }),
        );
    }
    let emit = |delta: Value, finish: Value| {
        format!(
            "data: {}\n\n",
            ubume_json::stringify(
                &json!({ "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
            )
        )
    };
    let mut pieces = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        let arguments = call["function"]["arguments"].as_str().expect("arguments");
        let (head, tail) = arguments.split_at(7.min(arguments.len()));
        pieces.push(emit(
            json!({ "tool_calls": [{
                "index": index,
                "id": call["id"],
                "type": "function",
                "function": { "name": call["function"]["name"], "arguments": head }
            }] }),
            Value::Null,
        ));
        pieces.push(emit(
            json!({ "tool_calls": [{ "index": index, "function": { "arguments": tail } }] }),
            Value::Null,
        ));
    }
    if let Some(text) = text {
        pieces.push(emit(json!({ "content": text }), Value::Null));
    }
    pieces.push(emit(
        json!({}),
        json!(if calls.is_empty() {
            "stop"
        } else {
            "tool_calls"
        }),
    ));
    pieces.push("data: [DONE]\n\n".to_string());
    LoopbackResponse::stream("text/event-stream", pieces, Duration::ZERO)
}

fn run_local(sandbox: &Sandbox, resume: Option<&str>, streaming: bool) -> Value {
    let workspace = sandbox.workspace().display().to_string();
    let mut args = vec![
        "exec",
        "--json",
        "--provider",
        "local",
        "--model",
        "fixture",
        "--cwd",
        &workspace,
        "-c",
        "approval_policy=\"never\"",
        "-c",
        "sandbox_mode=\"workspace-write\"",
        "--prompt",
        "perform the fixture tools",
    ];
    if let Some(id) = resume {
        args.extend(["--resume", id]);
    }
    let run = sandbox.run(&args);
    assert_eq!(run.code, Some(0), "{}", text_of(&run));
    let wanted = if streaming {
        "Local model generating"
    } else {
        "Local model response received"
    };
    assert!(run.stderr.contains(wanted), "{}", run.streams());
    if !streaming {
        assert!(
            !run.stderr.contains("Local model generating"),
            "{}",
            run.streams()
        );
    }
    let envelope = run.json();
    assert_eq!(envelope["ok"], true, "{}", run.stdout);
    envelope
}

fn local_cli(streaming: bool) {
    let script = Arc::new(Mutex::new(Script::default()));
    let handler = Arc::clone(&script);
    let server = LoopbackServer::start(move |request| local_answer(&handler, request, streaming));
    let sandbox = sandbox_for_local(&server, true);
    write_providers(
        &sandbox,
        &json!({
            "activeRoute": { "providerId": "local", "modelId": "fixture", "localBackend": "lm-studio" },
            "providers": { "local": {
                "baseUrl": format!("{}/v1", server.url()),
                "models": { "fixture": { "supportsStreaming": streaming } }
            } }
        }),
    );
    let workspace = sandbox.workspace();
    let first = run_local(&sandbox, None, streaming);
    assert_eq!(
        fs::read_to_string(workspace.join("note.txt")).expect("note.txt exists"),
        "after\n"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("command.txt")).expect("command.txt exists"),
        "executed"
    );
    {
        let script = script
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(script.saw_result);
        assert!(script.problems.is_empty(), "{:?}", script.problems);
    }
    let session = first["data"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_string();
    run_local(&sandbox, Some(&session), streaming);
    // A resumed process must not rerun the first turn's writes or lose its saved route.
    assert_eq!(
        fs::read_to_string(workspace.join("note.txt")).expect("note.txt exists"),
        "after\n"
    );
    let script = script
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(script.problems.is_empty(), "{:?}", script.problems);
}

#[test]
fn a_streaming_local_model_works_with_files_and_commands_without_node_or_bun() {
    local_cli(true);
}

#[test]
fn a_local_model_that_does_not_stream_works_without_node_or_bun() {
    local_cli(false);
}

fn sse(event: &str, data: Value) -> String {
    let mut object = ubume_json::Map::new();
    object.insert("type".into(), json!(event));
    if let Value::Object(fields) = data {
        object.extend(fields);
    }
    format!(
        "event: {event}\ndata: {}\n\n",
        ubume_json::stringify(&Value::Object(object))
    )
}

#[test]
fn an_anthropic_api_agent_works_without_node_or_bun() {
    anthropic_agent();
}

fn anthropic_agent() {
    #[derive(Default)]
    struct Seen {
        inference: usize,
        correlated: bool,
        problems: Vec<String>,
    }
    let seen = Arc::new(Mutex::new(Seen::default()));
    let handler = Arc::clone(&seen);
    let server = LoopbackServer::start(move |request| {
        if request.method == "GET" {
            return LoopbackResponse::json(
                200,
                &json!({ "data": [{ "id": "fixture", "type": "model", "display_name": "Fixture" }] }),
            );
        }
        let body = request.json();
        let mut seen = handler
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if request.path != "/v1/messages" {
            seen.problems.push(format!("url {}", request.path));
        }
        if body["stream"] != Value::Bool(true) {
            seen.problems.push("not streamed".into());
        }
        seen.inference += 1;
        let inference = seen.inference;
        seen.correlated |=
            ubume_json::stringify(&body["messages"]).contains("\"tool_use_id\":\"call-api\"");
        let mut pieces = vec![sse(
            "message_start",
            json!({ "message": {
                "id": format!("msg-{inference}"),
                "type": "message",
                "role": "assistant",
                "model": "fixture",
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": { "input_tokens": 100, "output_tokens": 1 }
            } }),
        )];
        if inference == 1 {
            pieces.push(sse(
                "content_block_start",
                json!({ "index": 0, "content_block": {
                    "type": "tool_use", "id": "call-api", "name": "write", "input": {}
                } }),
            ));
            pieces.push(sse(
                "content_block_delta",
                json!({ "index": 0, "delta": {
                    "type": "input_json_delta",
                    "partial_json": ubume_json::stringify(&json!({
                        "file_path": "api.txt",
                        "content": "actual API tool execution\n"
                    }))
                } }),
            ));
        } else {
            pieces.push(sse(
                "content_block_start",
                json!({ "index": 0, "content_block": { "type": "text", "text": "" } }),
            ));
            pieces.push(sse(
                "content_block_delta",
                json!({ "index": 0, "delta": { "type": "text_delta", "text": "Done with actual file" } }),
            ));
        }
        pieces.push(sse("content_block_stop", json!({ "index": 0 })));
        pieces.push(sse(
            "message_delta",
            json!({
                "delta": {
                    "stop_reason": if inference == 1 { "tool_use" } else { "end_turn" },
                    "stop_sequence": null
                },
                "usage": { "output_tokens": 20 }
            }),
        ));
        pieces.push(sse("message_stop", json!({})));
        LoopbackResponse::stream("text/event-stream", pieces, Duration::ZERO)
    });
    let sandbox = sandbox_for_local(&server, false);
    write_providers(
        &sandbox,
        &json!({ "providers": { "anthropic": {
            "api_key": "fixture-private-key",
            "base_url": format!("{}/v1", server.url()),
            "interaction_mode": "agent"
        } } }),
    );
    let workspace = sandbox.workspace();
    let run = sandbox.run(&[
        "exec",
        "--json",
        "--provider",
        "anthropic",
        "--model",
        "fixture",
        "--cwd",
        &workspace.display().to_string(),
        "-c",
        "approval_policy=\"never\"",
        "-c",
        "sandbox_mode=\"workspace-write\"",
        "create api.txt",
    ]);
    assert_eq!(run.code, Some(0), "{}", run.streams());
    assert_eq!(
        fs::read_to_string(workspace.join("api.txt")).expect("api.txt exists"),
        "actual API tool execution\n"
    );
    let seen = seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(seen.correlated);
    assert_eq!(seen.inference, 2);
    assert!(seen.problems.is_empty(), "{:?}", seen.problems);
}

#[test]
fn a_model_that_only_chats_answers_without_node_or_bun() {
    chat_only();
}

fn chat_only() {
    let problems = Arc::new(Mutex::new(Vec::<String>::new()));
    let saw_chat = Arc::new(Mutex::new(false));
    let (noted, chatted) = (Arc::clone(&problems), Arc::clone(&saw_chat));
    let server = LoopbackServer::start(move |request| {
        if let Some(models) = models_answer(request, "chat-fixture", false) {
            return models;
        }
        let body = request.json();
        let mut problems = noted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !body.get("tools").is_none_or(Value::is_null) {
            problems.push("tools were sent".into());
        }
        if body["model"] != "chat-fixture" {
            problems.push(format!("model {}", body["model"]));
        }
        if body["stream"] != Value::Bool(true) {
            problems.push("not streamed".into());
        }
        let users = body["messages"].as_array().map_or(0, |messages| {
            messages.iter().filter(|m| m["role"] == "user").count()
        });
        if users != 1 {
            problems.push(format!("{users} user messages"));
        }
        *chatted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        LoopbackResponse::stream(
            "text/event-stream",
            [
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hi there!\"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            ],
            Duration::ZERO,
        )
    });
    let sandbox = sandbox_for_local(&server, false);
    write_providers(
        &sandbox,
        &json!({
            "activeRoute": { "providerId": "local", "modelId": "chat-fixture", "localBackend": "lm-studio" },
            "providers": { "local": { "baseUrl": format!("{}/v1", server.url()) } }
        }),
    );
    let run = sandbox.run(&[
        "exec",
        "--json",
        "--benchmark-diagnostics",
        "--provider",
        "local",
        "--model",
        "chat-fixture",
        "--cwd",
        &sandbox.workspace().display().to_string(),
        "--prompt",
        "Hi",
    ]);
    assert_eq!(run.code, Some(0), "{}", run.streams());
    assert!(
        *saw_chat
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    );
    let envelope = run.json();
    assert_eq!(envelope["ok"], true);
    assert_eq!(
        envelope["data"]["text"].as_str().map(str::trim),
        Some("Hi there!")
    );
    assert!(run.stderr.contains("Chat-only model"), "{}", run.stderr);
    assert!(
        !run.stderr.contains("Small-context tool budget"),
        "{}",
        run.stderr
    );
    let problems = problems
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(problems.is_empty(), "{problems:?}");
}
