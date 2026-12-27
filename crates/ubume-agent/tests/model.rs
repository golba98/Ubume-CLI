//! The model client against what `parity/agent/model.ts` recorded from the reference, and
//! against the recorded conversations in `golden/agent/replay`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_agent::config::ModelConfig;
use ubume_agent::message::{ContentBlock, Message, ToolSchema};
use ubume_agent::model::{
    ImageSource, LocalModel, ModelClient, ModelRequest, Purpose, RequestImage,
};
use ubume_agent::stream::{BlockAssembler, StreamChunk};
use ubume_core::CancelToken;
use ubume_core::http::SystemHttp;
use ubume_core::provider_runtime::local_harness::config::{HarnessProtocol, HarnessThinking};
use ubume_testkit::{LoopbackRequest, LoopbackResponse, LoopbackServer, Report, load_golden};

/// The headers a model server acts on.
const HEADERS: [&str; 8] = [
    "authorization",
    "x-api-key",
    "anthropic-version",
    "anthropic-beta",
    "anthropic-dangerous-direct-browser-access",
    "x-app",
    "content-type",
    "accept",
];

#[derive(Deserialize)]
struct Golden {
    pictures: HashMap<String, Picture>,
    cases: Vec<Case>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Picture {
    media_type: String,
    data: String,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    config: Config,
    request: Asked,
    answer: Answer,
    cancel: Option<Value>,
    sent: Option<Sent>,
    chunks: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    protocol: String,
    path: String,
    api_key: String,
    model: String,
    context_window: u64,
    max_tokens: u64,
    streaming: bool,
    tools: bool,
    vision: bool,
    reasoning_effort: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asked {
    system: Option<String>,
    messages: Vec<Value>,
    tools: Vec<ToolSchema>,
    max_tokens: Option<u64>,
    purpose: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Answer {
    status: u16,
    content_type: String,
    pieces: Vec<String>,
    gap: Option<u64>,
    ending: Option<String>,
    filler: Option<usize>,
}

#[derive(Deserialize)]
struct Sent {
    path: String,
    headers: serde_json::Map<String, Value>,
    body: String,
}

struct Pictures(HashMap<String, Picture>);

impl ImageSource for Pictures {
    fn load(&self, attachment: &ubume_json::Value) -> Result<RequestImage, String> {
        let id = attachment["attachmentId"].as_str().unwrap_or_default();
        let picture = self.0.get(id).ok_or("no such picture")?;
        Ok(RequestImage {
            media_type: picture.media_type.clone(),
            data: base64::engine::general_purpose::STANDARD
                .decode(&picture.data)
                .map_err(|error| error.to_string())?,
        })
    }
}

fn model(url: &str, config: &Config, pictures: &HashMap<String, Picture>) -> LocalModel {
    let config = ModelConfig {
        protocol: if config.protocol == "anthropic-messages" {
            HarnessProtocol::AnthropicMessages
        } else {
            HarnessProtocol::OpenaiCompletions
        },
        base_url: format!("{url}{}", config.path),
        api_key: config.api_key.clone(),
        model: config.model.clone(),
        context_window: config.context_window,
        max_tokens: config.max_tokens,
        streaming: config.streaming,
        tools: config.tools,
        vision: config.vision,
        reasoning_effort: config.reasoning_effort.clone(),
        // The reference knows only the budget form.
        thinking: HarnessThinking::Budget,
    };
    LocalModel::new(
        config,
        Arc::new(SystemHttp),
        Arc::new(Pictures(pictures.clone())),
    )
}

fn request(case: &Case) -> ModelRequest {
    ModelRequest {
        provider: "ubume-local".into(),
        model: case.config.model.clone(),
        system: case.request.system.clone(),
        messages: case
            .request
            .messages
            .iter()
            .map(|message| Message::from_value(message).unwrap())
            .collect(),
        tools: case.request.tools.clone(),
        max_tokens: case.request.max_tokens,
        purpose: (case.request.purpose.as_deref() == Some("compaction"))
            .then_some(Purpose::Compaction),
        session: Some("session".into()),
    }
}

fn scripted(answer: &Answer) -> LoopbackResponse {
    let mut pieces: Vec<Vec<u8>> = answer
        .pieces
        .iter()
        .map(|piece| {
            base64::engine::general_purpose::STANDARD
                .decode(piece)
                .unwrap()
        })
        .collect();
    pieces.extend((0..answer.filler.unwrap_or(0)).map(|_| vec![b'x'; 1024 * 1024 - 1]));
    let response = if answer.status == 200 {
        LoopbackResponse::stream(
            &answer.content_type,
            pieces,
            Duration::from_millis(answer.gap.unwrap_or(4)),
        )
    } else {
        LoopbackResponse::status(answer.status)
            .header("content-type", &answer.content_type)
            .body(pieces.concat())
    };
    match answer.ending.as_deref() {
        Some("drop") => response.then_drop(),
        Some("stall") => response.then_stall(),
        _ => response,
    }
}

/// A server that reads a request and then closes the connection, or keeps it open and says
/// nothing.
struct Mute {
    url: String,
    requests: std::sync::mpsc::Receiver<LoopbackRequest>,
    _held: Arc<Mutex<Vec<TcpStream>>>,
}

fn mute(hang_up: bool) -> Mute {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, requests) = std::sync::mpsc::channel();
    let held = Arc::new(Mutex::new(Vec::new()));
    let kept = held.clone();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut seen = Vec::new();
            let mut buffer = [0; 8192];
            let (head, length) = loop {
                if let Some(at) = seen.windows(4).position(|window| window == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&seen[..at]).into_owned();
                    let length = head
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .map_or(0, |(_, value)| value.trim().parse().unwrap());
                    break (head, (at + 4, length));
                }
                let count = stream.read(&mut buffer).unwrap();
                assert!(count > 0, "the request was cut off");
                seen.extend_from_slice(&buffer[..count]);
            };
            while seen.len() < length.0 + length.1 {
                let count = stream.read(&mut buffer).unwrap();
                seen.extend_from_slice(&buffer[..count]);
            }
            let mut lines = head.lines();
            let mut first = lines.next().unwrap().split(' ');
            let request = LoopbackRequest {
                method: first.next().unwrap().to_string(),
                path: first.next().unwrap().to_string(),
                headers: lines
                    .filter_map(|line| line.split_once(':'))
                    .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_string()))
                    .collect(),
                body: seen[length.0..].to_vec(),
            };
            if hang_up {
                let _ = stream.flush();
                drop(stream);
            } else {
                kept.lock().unwrap().push(stream);
            }
            if sender.send(request).is_err() {
                return;
            }
        }
    });
    Mute {
        url,
        requests,
        _held: held,
    }
}

/// The one chunk of the reference that the types of this port cannot say, replaced only where it
/// is exactly this: arguments a server sends as an object are handed over as that object, where
/// `arguments_delta` is text. Here it is the text JavaScript makes of it, which is what the
/// reference's own guard reads and refuses.
fn expected(case: &str, chunk: &Value) -> Value {
    let mut chunk = chunk.clone();
    if case == "openai arguments as an object" && chunk["argumentsDelta"].is_object() {
        chunk["argumentsDelta"] = "[object Object]".into();
    }
    chunk
}

/// Order of keys counts: chunks and replay states are written to the session log.
fn written(chunks: &[Value]) -> Vec<String> {
    chunks.iter().map(ubume_json::stringify).collect()
}

fn value(chunk: &StreamChunk) -> Value {
    let mut value = serde_json::to_value(chunk).unwrap();
    // A Messages answer is saved with the fingerprint of what it rested on, which the
    // reference did not keep. Only that key is taken out; everything else is compared.
    if let Some(response) = value.pointer_mut("/replayState/response")
        && response["api"] == "anthropic-messages"
    {
        let fingerprint = response.as_object_mut().unwrap().shift_remove("prefix");
        assert!(fingerprint.is_some_and(|found| found.as_str().is_some_and(|f| f.len() == 64)));
    }
    value
}

fn replay(name: &str) {
    let golden: Golden = load_golden("agent", &format!("{name}.json"));
    let mut report = Report::default();
    for case in &golden.cases {
        let cancel = CancelToken::new();
        if case.cancel.as_ref().is_some_and(|at| at == "start") {
            cancel.cancel();
        }
        let ending = case.answer.ending.as_deref();
        let mut server = None;
        let mut silent = None;
        let url = if matches!(ending, Some("silent" | "hangup")) {
            let mute = mute(ending == Some("hangup"));
            let url = mute.url.clone();
            silent = Some(mute);
            url
        } else {
            let answer = case.answer.clone();
            let started = LoopbackServer::start(move |_| scripted(&answer));
            let url = started.url().to_string();
            server = Some(started);
            url
        };
        let client = model(&url, &case.config, &golden.pictures);
        let request = request(case);
        let mut chunks = Vec::new();
        let mut seen = None;
        std::thread::scope(|scope| {
            if case
                .cancel
                .as_ref()
                .is_some_and(|at| at == "before-headers")
            {
                let (cancel, silent, seen) = (cancel.clone(), silent.take(), &mut seen);
                scope.spawn(move || {
                    let silent = silent.unwrap();
                    *seen = Some(silent.requests.recv().unwrap());
                    cancel.cancel();
                    // Kept open until the client has given up.
                    std::thread::sleep(Duration::from_millis(200));
                });
            }
            client.stream(&request, &cancel, &mut |chunk| {
                let at_end = matches!(chunk, StreamChunk::Finish { .. });
                chunks.push(value(&chunk));
                match &case.cancel {
                    Some(Value::Number(after)) if after.as_u64() == Some(chunks.len() as u64) => {
                        cancel.cancel();
                    }
                    Some(at) if at == "end" && at_end => cancel.cancel(),
                    _ => {}
                }
            });
        });
        let received = server
            .as_ref()
            .and_then(|server| server.requests().into_iter().next())
            .or(seen)
            .or_else(|| {
                silent.and_then(|silent| silent.requests.recv_timeout(Duration::from_secs(1)).ok())
            });
        let want: Vec<Value> = case
            .chunks
            .iter()
            .map(|chunk| expected(&case.name, chunk))
            .collect();
        report.check(
            || format!("{}: chunks", case.name),
            written(&chunks),
            written(&want),
        );
        report.check(
            || format!("{}: whether a request was sent", case.name),
            received.is_some(),
            case.sent.is_some(),
        );
        if let (Some(received), Some(sent)) = (received, &case.sent) {
            report.check(
                || format!("{}: path", case.name),
                &received.path,
                &sent.path,
            );
            let headers: serde_json::Map<String, Value> = HEADERS
                .iter()
                .filter_map(|name| Some(((*name).to_string(), received.header(name)?.into())))
                .collect();
            report.check(
                || format!("{}: headers", case.name),
                &headers,
                &sent.headers,
            );
            // Beyond the reference: the level also goes as `output_config.effort`, after
            // everything else in the body.
            let mut body = sent.body.clone();
            if case.config.protocol == "anthropic-messages"
                && let Some(effort) = &case.config.reasoning_effort
                && let Some(rest) = body.strip_suffix('}')
            {
                body = format!("{rest},\"output_config\":{{\"effort\":\"{effort}\"}}}}");
            }
            report.check(
                || format!("{}: body", case.name),
                received.body_text(),
                body,
            );
            report.check(
                || format!("{}: user agent", case.name),
                received.header("user-agent"),
                Some(concat!("ubume/", env!("CARGO_PKG_VERSION"))),
            );
            report.check(
                || format!("{}: headers of the SDKs", case.name),
                received
                    .headers
                    .iter()
                    .any(|(name, _)| name.starts_with("x-stainless") || name == "accept-language"),
                false,
            );
        }
    }
    report.finish(name);
}

#[test]
fn requests_match_the_reference_byte_for_byte() {
    replay("model_requests");
}

/// The reference's library sends such a key as a bearer token and names itself Claude Code.
#[test]
fn a_subscription_token_is_sent_like_any_other_key() {
    let server = LoopbackServer::start(|_| LoopbackResponse::text(401, "{}"));
    let config = ModelConfig {
        protocol: HarnessProtocol::AnthropicMessages,
        base_url: server.url().to_string(),
        api_key: "sk-ant-oat01-example".into(),
        model: "fixture".into(),
        context_window: 200_000,
        max_tokens: 8192,
        streaming: true,
        tools: true,
        vision: false,
        reasoning_effort: None,
        thinking: HarnessThinking::Adaptive,
    };
    let client = LocalModel::new(
        config,
        Arc::new(SystemHttp),
        Arc::new(Pictures(HashMap::new())),
    );
    let request = ModelRequest {
        provider: "ubume-local".into(),
        model: "fixture".into(),
        system: Some("Be brief.".into()),
        messages: Vec::new(),
        tools: Vec::new(),
        max_tokens: None,
        purpose: None,
        session: None,
    };
    client.stream(&request, &CancelToken::new(), &mut |_| {});
    let sent = server.requests().remove(0);
    assert_eq!(sent.header("x-api-key"), Some("sk-ant-oat01-example"));
    assert_eq!(sent.header("authorization"), None);
    assert_eq!(sent.header("x-app"), None);
    assert!(!sent.body_text().contains("Claude Code"));
    let agent = sent.header("user-agent").unwrap();
    assert!(agent.starts_with("ubume/"), "{agent}");
}

#[test]
fn answers_split_anywhere_give_the_reference_chunks() {
    replay("model_answers");
}

#[test]
fn failures_are_named_as_the_reference_names_them() {
    replay("model_errors");
}

#[test]
fn every_overflow_and_quota_wording_is_told_apart() {
    replay("model_texts");
}

#[test]
fn cancellation_ends_an_answer_as_the_reference_does() {
    replay("model_cancel");
}

#[test]
fn a_blocked_read_ends_soon_after_the_cancellation() {
    for (protocol, streaming, tools) in [
        ("openai-completions", true, true),
        ("openai-completions", true, false),
        ("openai-completions", false, true),
        ("anthropic-messages", true, true),
    ] {
        for before_the_head in [true, false] {
            let config = Config {
                protocol: protocol.into(),
                path: String::new(),
                api_key: "key".into(),
                model: "fixture".into(),
                context_window: 32_000,
                max_tokens: 4096,
                streaming,
                tools,
                vision: false,
                reasoning_effort: None,
            };
            let silent = before_the_head.then(|| mute(false));
            let server = LoopbackServer::start(|_| {
                LoopbackResponse::stream("text/event-stream", [": wait\n\n"], Duration::ZERO)
                    .then_stall()
            });
            let url = silent.as_ref().map_or(server.url(), |silent| &silent.url);
            let client = model(url, &config, &HashMap::new());
            let request = ModelRequest {
                provider: "ubume-local".into(),
                model: "fixture".into(),
                system: None,
                messages: Vec::new(),
                tools: Vec::new(),
                max_tokens: None,
                purpose: None,
                session: None,
            };
            let cancel = CancelToken::new();
            let token = cancel.clone();
            let canceller = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                token.cancel();
                Instant::now()
            });
            let mut finishes = 0;
            client.stream(&request, &cancel, &mut |chunk| {
                finishes += usize::from(matches!(chunk, StreamChunk::Finish { .. }));
            });
            let waited = canceller.join().unwrap().elapsed();
            assert!(
                waited < Duration::from_millis(500),
                "{protocol} {streaming} {tools} {before_the_head}: {waited:?}"
            );
            assert_eq!(finishes, 1);
        }
    }
}

// The four recorded conversations that show what a model client hands over.

fn frames(anthropic: bool, pieces: &[Value], done: bool) -> Vec<String> {
    let mut frames: Vec<String> = pieces
        .iter()
        .map(|piece| {
            if anthropic {
                let kind = piece["type"].as_str().unwrap_or_default();
                format!("event: {kind}\ndata: {piece}\n\n")
            } else {
                format!("data: {piece}\n\n")
            }
        })
        .collect();
    if done {
        frames.push("data: [DONE]\n\n".into());
    }
    frames
}

/// The server answer of one entry of a scenario, as `tests/replay/mock_model.rs` gives it.
fn recorded(anthropic: bool, response: &Value) -> LoopbackResponse {
    let ending = response["ending"].as_str();
    let done = !anthropic && ending.is_none();
    let stream = |pieces: &[Value]| {
        LoopbackResponse::stream(
            "text/event-stream",
            frames(anthropic, pieces, done),
            Duration::ZERO,
        )
    };
    let answer = if let Some(pieces) = response["stream"].as_array() {
        stream(pieces)
    } else if let Some(text) = response["text"].as_str() {
        stream(&[
            json!({ "choices": [{ "index": 0, "delta": { "role": "assistant", "content": text }, "finish_reason": null }] }),
            json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] }),
            json!({ "choices": [], "usage": { "prompt_tokens": 100, "completion_tokens": 5, "total_tokens": 105 } }),
        ])
    } else {
        let status = response["status"].as_u64().unwrap_or(200) as u16;
        LoopbackResponse::json(status, &response["body"])
    };
    match ending {
        Some("drop") => answer.then_drop(),
        Some("stall") => answer.then_stall(),
        _ => answer,
    }
}

/// The tools a recorded request offered.
fn offered(body: &Value) -> Vec<ToolSchema> {
    let tools = body["tools"].as_array().cloned().unwrap_or_default();
    tools
        .iter()
        .map(|tool| {
            let tool = tool.get("function").unwrap_or(tool);
            let parameters = tool.get("parameters").unwrap_or(&tool["input_schema"]);
            serde_json::from_value(json!({
                "name": tool["name"],
                "description": tool["description"],
                "parameters": parameters,
            }))
            .unwrap()
        })
        .collect()
}

#[test]
fn the_recorded_conversations_hand_over_the_same_chunks() {
    let mut report = Report::default();
    for name in ["retries", "anthropic", "whole_answers", "chat_only"] {
        let path = format!(
            "{}/../../parity/agent/scenarios/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let scenario: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let golden: Value = load_golden("agent", &format!("replay/{name}.json"));
        let anthropic = scenario["protocol"] == "anthropic";
        let tools = offered(&golden["requests"][0]["body"]);
        let mut responses = scenario["responses"].as_array().unwrap().clone();
        // The answer that may be given again is given to both later prompts.
        if let Some(again) = responses.iter().find(|one| one["repeat"] == true).cloned() {
            responses.push(again);
        }
        let config = Config {
            protocol: if anthropic {
                "anthropic-messages"
            } else {
                "openai-completions"
            }
            .into(),
            path: if anthropic { "" } else { "/v1" }.into(),
            api_key: "replay-key".into(),
            model: "fixture".into(),
            context_window: 128_000,
            max_tokens: 8192,
            streaming: scenario["streaming"].as_bool().unwrap_or(true),
            tools: scenario["tools"].as_bool().unwrap_or(true),
            vision: false,
            reasoning_effort: None,
        };
        let mut chunks = Vec::new();
        for response in responses {
            let server = LoopbackServer::start(move |_| recorded(anthropic, &response));
            let request = ModelRequest {
                provider: "ubume-local".into(),
                model: "fixture".into(),
                system: None,
                messages: Vec::new(),
                tools: tools.clone(),
                max_tokens: None,
                purpose: None,
                session: None,
            };
            model(server.url(), &config, &HashMap::new()).stream(
                &request,
                &CancelToken::new(),
                &mut |chunk| chunks.push(value(&chunk)),
            );
        }
        let want: Vec<Value> = golden["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|log| log.as_array().unwrap())
            .filter(|event| event["type"] == "assistant/chunk")
            .map(|event| event["data"]["chunk"].clone())
            .collect();
        report.check(|| name.to_string(), written(&chunks), written(&want));
    }
    report.finish("the recorded conversations");
}

// ── Levels on the Anthropic API ─────────────────────────────────────────────────────────

/// A stream of one answer made of `blocks` (a start and its deltas each), ended for `reason`.
fn claude_stream(blocks: &[(Value, &[Value])], reason: &str) -> Vec<String> {
    let mut events = vec![json!({ "type": "message_start", "message": { "id": "msg_1" } })];
    for (index, (block, deltas)) in blocks.iter().enumerate() {
        events
            .push(json!({ "type": "content_block_start", "index": index, "content_block": block }));
        for delta in *deltas {
            events.push(json!({ "type": "content_block_delta", "index": index, "delta": delta }));
        }
        events.push(json!({ "type": "content_block_stop", "index": index }));
    }
    events.push(json!({ "type": "message_delta", "delta": { "stop_reason": reason } }));
    events.push(json!({ "type": "message_stop" }));
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect()
}

fn claude_server(events: Vec<String>) -> LoopbackServer {
    LoopbackServer::start(move |_| {
        LoopbackResponse::stream("text/event-stream", events.clone(), Duration::ZERO)
    })
}

fn claude_client(url: &str, level: Option<&str>, thinking: HarnessThinking) -> LocalModel {
    let config = ModelConfig {
        protocol: HarnessProtocol::AnthropicMessages,
        base_url: url.into(),
        api_key: "key".into(),
        model: "claude-test".into(),
        context_window: 200_000,
        max_tokens: 32_768,
        streaming: true,
        tools: true,
        vision: false,
        reasoning_effort: level.map(str::to_string),
        thinking,
    };
    LocalModel::new(
        config,
        Arc::new(SystemHttp),
        Arc::new(Pictures(HashMap::new())),
    )
}

fn user(text: &str) -> Message {
    Message::from_value(&ubume_json::json!({
        "id": "m1",
        "role": "user",
        "content": [{ "type": "text", "text": text }],
        "source": { "kind": "user" },
    }))
    .unwrap()
}

fn claude_request(messages: Vec<Message>, purpose: Option<Purpose>) -> ModelRequest {
    ModelRequest {
        provider: "ubume-local".into(),
        model: "claude-test".into(),
        system: None,
        messages,
        tools: Vec::new(),
        max_tokens: purpose.map(|_| 8192),
        purpose,
        session: None,
    }
}

/// The body sent for one request, without the conversation itself.
fn settings_sent(
    level: Option<&str>,
    thinking: HarnessThinking,
    purpose: Option<Purpose>,
) -> Value {
    let server = claude_server(claude_stream(&[], "end_turn"));
    let client = claude_client(server.url(), level, thinking);
    client.stream(
        &claude_request(vec![user("Hi")], purpose),
        &CancelToken::new(),
        &mut |_| {},
    );
    let mut body: Value = serde_json::from_slice(&server.requests()[0].body).unwrap();
    let fields = body.as_object_mut().unwrap();
    fields.remove("messages");
    body
}

fn plain_settings(max_tokens: u64) -> Value {
    json!({ "model": "claude-test", "max_tokens": max_tokens, "stream": true })
}

#[test]
fn each_level_is_sent_as_the_effort_with_adaptive_thinking() {
    for level in ["low", "medium", "high", "xhigh", "max"] {
        let mut want = plain_settings(32_768);
        want["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
        want["output_config"] = json!({ "effort": level });
        let sent = settings_sent(Some(level), HarnessThinking::Adaptive, None);
        assert_eq!(sent, want, "{level}");
    }
}

#[test]
fn default_sends_neither_thinking_nor_an_effort() {
    for thinking in [
        HarnessThinking::Adaptive,
        HarnessThinking::Budget,
        HarnessThinking::Unsupported,
    ] {
        assert_eq!(settings_sent(None, thinking, None), plain_settings(32_768));
    }
}

#[test]
fn a_model_that_cannot_stop_thinking_shows_it_at_default_too() {
    let mut want = plain_settings(32_768);
    want["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
    assert_eq!(
        settings_sent(None, HarnessThinking::AlwaysOn, None),
        want,
        "no effort is named"
    );
    want["output_config"] = json!({ "effort": "low" });
    assert_eq!(
        settings_sent(Some("low"), HarnessThinking::AlwaysOn, None),
        want
    );
}

#[test]
fn a_model_without_adaptive_thinking_gets_a_budget_and_leaves_room_to_answer() {
    for (level, budget) in [("low", 2048), ("medium", 8192), ("high", 16_384)] {
        let mut want = plain_settings(32_768);
        want["thinking"] =
            json!({ "type": "enabled", "budget_tokens": budget, "display": "summarized" });
        want["output_config"] = json!({ "effort": level });
        assert_eq!(
            settings_sent(Some(level), HarnessThinking::Budget, None),
            want
        );
    }
}

#[test]
fn a_model_that_does_not_think_gets_only_the_effort() {
    let mut want = plain_settings(32_768);
    want["output_config"] = json!({ "effort": "low" });
    let sent = settings_sent(Some("low"), HarnessThinking::Unsupported, None);
    assert_eq!(sent, want);
}

#[test]
fn a_summary_is_asked_at_the_same_level_with_room_to_think() {
    let mut want = plain_settings(32_768);
    want["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
    want["output_config"] = json!({ "effort": "max" });
    let compaction = Some(Purpose::Compaction);
    let sent = settings_sent(Some("max"), HarnessThinking::Adaptive, compaction);
    assert_eq!(sent, want);
}

#[test]
fn a_summary_at_default_has_room_for_the_thinking_the_model_does_unasked() {
    let compaction = Some(Purpose::Compaction);
    for thinking in [HarnessThinking::Adaptive, HarnessThinking::Budget] {
        let sent = settings_sent(None, thinking, compaction);
        assert_eq!(sent, plain_settings(32_768), "{thinking:?}");
    }
    let sent = settings_sent(None, HarnessThinking::AlwaysOn, compaction);
    assert_eq!(sent["max_tokens"], 32_768);
    // A model that cannot think keeps the summary's own limit.
    let sent = settings_sent(None, HarnessThinking::Unsupported, compaction);
    assert_eq!(sent, plain_settings(8192));
}

#[test]
fn thinking_goes_back_with_its_signature_on_the_next_turn() {
    let tool = json!({ "type": "tool_use", "id": "toolu_1", "name": "read", "input": {} });
    // One block with a readable summary, one with none, one redacted.
    let server = claude_server(claude_stream(
        &[
            (
                json!({ "type": "thinking", "thinking": "", "signature": "" }),
                &[
                    json!({ "type": "thinking_delta", "thinking": "Look first." }),
                    json!({ "type": "signature_delta", "signature": "sig-1" }),
                ],
            ),
            (
                json!({ "type": "thinking", "thinking": "", "signature": "" }),
                &[json!({ "type": "signature_delta", "signature": "sig-2" })],
            ),
            (
                json!({ "type": "redacted_thinking", "data": "opaque" }),
                &[],
            ),
            (tool, &[]),
        ],
        "tool_use",
    ));
    let client = claude_client(server.url(), Some("high"), HarnessThinking::Adaptive);
    let mut answer = BlockAssembler::new();
    let mut request = claude_request(vec![user("Read it")], None);
    request.tools = vec![ToolSchema {
        name: "read".into(),
        description: "Reads a file.".into(),
        parameters: ubume_json::Object::new(),
    }];
    client.stream(&request, &CancelToken::new(), &mut |chunk| {
        answer.push(&chunk);
    });
    let reply = answer.message("ubume-local", "claude-test").unwrap();
    request.messages.push(reply);
    client.stream(&request, &CancelToken::new(), &mut |_| {});
    let second: Value = serde_json::from_slice(&server.requests()[1].body).unwrap();
    let content = &second["messages"][1]["content"];
    assert_eq!(
        content.as_array().unwrap()[..3],
        [
            json!({ "type": "thinking", "thinking": "Look first.", "signature": "sig-1" }),
            json!({ "type": "thinking", "thinking": "", "signature": "sig-2" }),
            json!({ "type": "redacted_thinking", "data": "opaque" }),
        ],
        "{content}"
    );
}

#[test]
fn the_apis_own_words_about_a_level_are_shown() {
    let words = "output_config.effort: xhigh is not supported by this model.";
    let server = LoopbackServer::start(move |_| {
        LoopbackResponse::json(
            400,
            &ubume_json::json!({
                "type": "error",
                "error": { "type": "invalid_request_error", "message": words },
            }),
        )
    });
    let client = claude_client(server.url(), Some("xhigh"), HarnessThinking::Adaptive);
    let mut finished = Vec::new();
    client.stream(
        &claude_request(vec![user("Hi")], None),
        &CancelToken::new(),
        &mut |chunk| finished.push(value(&chunk)),
    );
    let shown = finished.last().unwrap().to_string();
    assert!(shown.contains(words), "{shown}");
}

// Thinking is only sent back while what stood before it is what stands before it now.

const UNBOUND: &str = "messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation.";

/// A conversation with a server whose answers each hold one signed thinking block: `sig-1` for
/// the first request it gets, `sig-2` for the second, and so on.
struct Talk {
    server: LoopbackServer,
    client: LocalModel,
    request: ModelRequest,
}

fn signed(number: usize) -> Vec<String> {
    claude_stream(
        &[
            (
                json!({ "type": "thinking", "thinking": "", "signature": "" }),
                &[json!({ "type": "signature_delta", "signature": format!("sig-{number}") })],
            ),
            (
                json!({ "type": "text", "text": format!("Answer {number}.") }),
                &[],
            ),
        ],
        "end_turn",
    )
}

fn has_thinking(body: &[u8]) -> bool {
    !signatures(&serde_json::from_slice(body).unwrap()).is_empty()
}

fn signatures(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
        .filter_map(|block| block["signature"].as_str().map(str::to_string))
        .collect()
}

fn refusal(words: &str) -> LoopbackResponse {
    LoopbackResponse::json(
        400,
        &ubume_json::json!({
            "type": "error",
            "error": { "type": "invalid_request_error", "message": words },
        }),
    )
}

impl Talk {
    /// `refuses` says which request bodies the server turns down, and with what words.
    fn refusing(
        thinking: HarnessThinking,
        refuses: impl Fn(&[u8]) -> Option<&'static str> + Send + Sync + 'static,
    ) -> Talk {
        let asked = AtomicUsize::new(0);
        let server = LoopbackServer::start(move |request| {
            let number = asked.fetch_add(1, Ordering::SeqCst) + 1;
            match refuses(&request.body) {
                Some(words) => refusal(words),
                None => {
                    LoopbackResponse::stream("text/event-stream", signed(number), Duration::ZERO)
                }
            }
        });
        let client = claude_client(server.url(), Some("high"), thinking);
        let mut request = claude_request(Vec::new(), None);
        request.system = Some("Be brief.".into());
        Talk {
            server,
            client,
            request,
        }
    }

    fn new() -> Talk {
        Talk::refusing(HarnessThinking::Adaptive, |_| None)
    }

    /// Sends the conversation as it stands, without keeping the answer. Returns the answer and
    /// the signatures that went out.
    fn send(&self) -> (BlockAssembler, Vec<String>) {
        let mut answer = BlockAssembler::new();
        self.client
            .stream(&self.request, &CancelToken::new(), &mut |chunk| {
                answer.push(&chunk);
            });
        let last = self.server.requests().pop().unwrap();
        (
            answer,
            signatures(&serde_json::from_slice(&last.body).unwrap()),
        )
    }

    /// One turn: says something, sends, and keeps the answer. Returns what went out.
    fn say(&mut self, text: &str) -> Vec<String> {
        self.request.messages.push(user(text));
        let (answer, sent) = self.send();
        let reply = answer.message("ubume-local", "claude-test").unwrap();
        self.request.messages.push(reply);
        sent
    }

    fn rewrite(&mut self, index: usize, text: &str) {
        self.request.messages[index].content = vec![ContentBlock::text(text)];
    }
}

fn read_tool(description: &str) -> ToolSchema {
    ToolSchema {
        name: "read".into(),
        description: description.into(),
        parameters: ubume_json::Object::new(),
    }
}

#[test]
fn an_unchanged_conversation_sends_all_its_thinking_back() {
    let mut talk = Talk::new();
    talk.say("one");
    assert_eq!(talk.say("two"), ["sig-1"]);
    assert_eq!(talk.say("three"), ["sig-1", "sig-2"]);

    // The request for a summary repeats the system prompt and tools, so it keeps its own.
    let mut head = talk.request.messages[..4].to_vec();
    head.push(user("Summarize."));
    talk.request.messages = head;
    talk.request.purpose = Some(Purpose::Compaction);
    talk.request.max_tokens = Some(8192);
    assert_eq!(talk.send().1, ["sig-1", "sig-2"]);
}

#[test]
fn thinking_made_before_a_shortened_message_is_left_out_and_later_thinking_stays() {
    let mut talk = Talk::new();
    talk.say("one");
    talk.say("two, at great length");
    talk.say("three, at great length");
    // Messages: user, answer 1, user, answer 2, user, answer 3.
    talk.rewrite(2, "two, shortened");
    assert_eq!(talk.say("four"), ["sig-1"]);
    assert_eq!(talk.say("five"), ["sig-1", "sig-4"]);
    // Shortening a later message takes what was made after that one, and no earlier one.
    talk.rewrite(4, "three, shortened");
    assert_eq!(talk.say("six"), ["sig-1"]);
    assert_eq!(talk.say("seven"), ["sig-1", "sig-6"]);
    // The answers themselves are all still there.
    let last = talk.server.requests().pop().unwrap();
    let text = String::from_utf8(last.body).unwrap();
    for number in 1..=6 {
        assert!(text.contains(&format!("Answer {number}.")), "{number}");
    }
}

#[test]
fn a_summary_in_the_place_of_old_turns_takes_the_thinking_of_the_turns_kept() {
    let mut talk = Talk::new();
    talk.say("one");
    talk.say("two");
    talk.say("three");
    talk.request
        .messages
        .splice(0..2, [user("Summary of the start.")]);
    assert_eq!(talk.say("four"), Vec::<String>::new());
    assert_eq!(talk.say("five"), ["sig-4"]);
}

#[test]
fn a_changed_system_prompt_or_changed_tools_take_the_thinking_made_before() {
    let mut talk = Talk::new();
    talk.say("one");
    talk.request.system = Some("Be thorough.".into());
    assert_eq!(talk.say("two"), Vec::<String>::new());
    assert_eq!(talk.say("three"), ["sig-2"]);
    talk.request.tools = vec![read_tool("Reads a file.")];
    assert_eq!(talk.say("four"), Vec::<String>::new());
    assert_eq!(talk.say("five"), ["sig-4"]);
    talk.request.tools = vec![read_tool("Reads one file.")];
    assert_eq!(talk.say("six"), Vec::<String>::new());
}

#[test]
fn a_saved_conversation_keeps_its_thinking_in_a_new_process() {
    let mut talk = Talk::new();
    talk.say("one");
    talk.say("two");
    let saved: Vec<ubume_json::Value> = talk
        .request
        .messages
        .iter()
        .map(Message::to_value)
        .collect();

    let mut again = Talk::new();
    again.request.messages = saved
        .iter()
        .map(|message| Message::from_value(message).unwrap())
        .collect();
    assert_eq!(again.say("three"), ["sig-1", "sig-2"]);
}

#[test]
fn an_answer_saved_without_a_fingerprint_is_sent_without_its_thinking() {
    let mut talk = Talk::new();
    talk.say("one");
    // As an older version saved it.
    let mut saved = talk.request.messages[1].to_value();
    let removed = saved["source"]["replayState"]["response"]
        .as_object_mut()
        .unwrap()
        .shift_remove("prefix");
    assert!(removed.is_some(), "{saved:?}");
    talk.request.messages[1] = Message::from_value(&saved).unwrap();
    assert_eq!(talk.say("two"), Vec::<String>::new());
    let last = talk.server.requests().pop().unwrap();
    assert!(String::from_utf8(last.body).unwrap().contains("Answer 1."));
}

#[test]
fn a_model_on_token_budgets_keeps_its_thinking_whatever_changed() {
    let mut talk = Talk::refusing(HarnessThinking::Budget, |_| None);
    talk.say("one");
    talk.request.system = Some("Be thorough.".into());
    assert_eq!(talk.say("two"), ["sig-1"]);
}

#[test]
fn thinking_the_api_will_not_take_back_is_left_out_from_then_on() {
    static REFUSE: AtomicBool = AtomicBool::new(false);
    let mut talk = Talk::refusing(HarnessThinking::Adaptive, |body| {
        (REFUSE.load(Ordering::SeqCst) && has_thinking(body)).then_some(UNBOUND)
    });
    talk.say("one");
    talk.say("two");
    REFUSE.store(true, Ordering::SeqCst);
    assert_eq!(talk.say("three"), Vec::<String>::new());
    assert_eq!(talk.server.requests().len(), 4);
    REFUSE.store(false, Ordering::SeqCst);
    // The answer that came without the old thinking is the first whose thinking goes back.
    assert_eq!(talk.say("four"), ["sig-4"]);
}

#[test]
fn a_refusal_is_tried_again_once_and_only_for_thinking_that_no_longer_fits() {
    static SEEN: AtomicBool = AtomicBool::new(false);
    // The server takes the first turn and then turns down everything, thinking or not.
    let mut talk = Talk::refusing(HarnessThinking::Adaptive, |_| {
        SEEN.swap(true, Ordering::SeqCst).then_some(UNBOUND)
    });
    talk.say("one");
    talk.request.messages.push(user("two"));
    let (answer, _) = talk.send();
    assert_eq!(talk.server.requests().len(), 3);
    assert!(format!("{:?}", answer.finish()).contains("different conversation"));
    // Without thinking in the request there is nothing to leave out.
    talk.request.messages = vec![user("again")];
    talk.send();
    assert_eq!(talk.server.requests().len(), 4);

    static OTHER: AtomicBool = AtomicBool::new(false);
    let mut talk = Talk::refusing(HarnessThinking::Adaptive, |_| {
        OTHER
            .swap(true, Ordering::SeqCst)
            .then_some("max_tokens: too large")
    });
    talk.say("one");
    talk.request.messages.push(user("two"));
    talk.send();
    assert_eq!(talk.server.requests().len(), 2);
}
