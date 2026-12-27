//! Replays the size limits of Vibe's output handling against the reference
//! (`parity/core/vibe_limits.ts`): the cap on plain headless output, the 8 MiB cap on one
//! protocol record in both transports, and the cuts that shorten tool labels and summaries,
//! including cuts through an emoji, where the half character is dropped (DIVERGENCES.md,
//! entry 4). Inputs are rebuilt from the golden's piece lists; long outputs compare as digests.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use ubume_core::clock::{Clock, Millis};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::mistral_vibe::{VibeStreamOptions, VibeStreamParser};
use ubume_core::provider_runtime::vibe_acp::{VibeAcpMode, VibeAcpTurn, VibeAcpTurnOptions};
use ubume_core::providers::types::{
    ProviderEvent, RunHandlers, ToolApprovalDecision, ToolApprovalRequest, ToolApprovalResult,
};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};
use ubume_text::js;

#[derive(Deserialize)]
struct Piece {
    text: String,
    count: Option<usize>,
}

fn build(pieces: &[Piece]) -> String {
    pieces
        .iter()
        .map(|piece| piece.text.repeat(piece.count.unwrap_or(1)))
        .collect()
}

#[derive(Deserialize)]
struct StreamCase {
    name: String,
    chunks: Vec<Vec<Piece>>,
    flush: bool,
    out: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AcpCase {
    name: String,
    before_prompt: bool,
    chunks: Vec<Vec<Piece>>,
    out: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    streams: Vec<StreamCase>,
    acp_turns: Vec<AcpCase>,
}

/// A long string as its length, hash and ends, as the golden records it.
fn digest(text: &str) -> Value {
    if js::utf16_len(text) <= 200 {
        return json!(text);
    }
    let hash: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let points: Vec<char> = text.chars().collect();
    json!({
        "length": js::utf16_len(text) as f64,
        "sha256": hash,
        "head": points[..20].iter().collect::<String>(),
        "tail": points[points.len() - 20..].iter().collect::<String>(),
    })
}

fn digest_all(value: &Value) -> Value {
    match value {
        Value::String(text) => digest(text),
        Value::Array(items) => Value::Array(items.iter().map(digest_all).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| (key.clone(), digest_all(value)))
                .collect(),
        ),
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        other => other.clone(),
    }
}

/// A clock that moves ten milliseconds each time it is read, as the reference's patched
/// `Date.now` did.
#[derive(Default)]
struct Ticks(Mutex<u64>);

impl Clock for Ticks {
    fn now_ms(&self) -> Millis {
        let mut tick = self.0.lock().unwrap();
        *tick += 1;
        3_000_000.0 + *tick as f64 * 10.0
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }
}

/// Keeps assistant text, progress and tool activity in the reference recorder's shape.
#[derive(Default)]
struct Recorder(Mutex<Vec<Value>>);

/// The activity as the reference reports it: no golden knows the row details.
fn recorded_tool(mut activity: ubume_core::session::types::RunToolActivity) -> Value {
    *activity.details = Default::default();
    serde_json::to_value(&activity).unwrap()
}

impl RunHandlers for Recorder {
    fn event(&self, event: ProviderEvent) {
        let entry = match event {
            ProviderEvent::AssistantDelta(delta) => json!(["delta", delta]),
            ProviderEvent::Progress(update) => json!(["progress", update]),
            ProviderEvent::ToolActivity(activity) => json!(["tool", recorded_tool(activity)]),
            _ => return,
        };
        self.0.lock().unwrap().push(entry);
    }

    fn tool_approval(
        &self,
        _request: ToolApprovalRequest,
        _withdrawn: &ubume_core::cancel::CancelToken,
    ) -> ToolApprovalResult {
        ToolApprovalResult::Decision(ToolApprovalDecision::Deny)
    }
}

#[test]
fn size_limits_match_the_reference() {
    let golden: Golden = load_golden("core", "vibe_limits.json");
    let mut report = Report::default();
    for case in &golden.streams {
        let recorder = Arc::new(Recorder::default());
        let mut parser = VibeStreamParser::new(
            recorder.clone(),
            VibeStreamOptions::default(),
            Arc::new(Ticks::default()),
        );
        for pieces in &case.chunks {
            parser.push(&build(pieces));
        }
        if case.flush {
            parser.flush();
        }
        let events = recorder.0.lock().unwrap().clone();
        let got = digest_all(&json!({
            "events": events,
            "error": parser.error(),
            "finalText": parser.final_text(),
            "assistantText": parser.assistant_text(),
            "productive": parser.productive(),
        }));
        report.check(
            || format!("stream {}", case.name),
            got,
            digest_all(&case.out),
        );
    }

    for case in &golden.acp_turns {
        let recorder = Arc::new(Recorder::default());
        let writes = Arc::new(Mutex::new(Vec::<String>::new()));
        let outcomes = Arc::new(Mutex::new(Vec::<Value>::new()));
        let (written, ended, failed) = (
            Arc::clone(&writes),
            Arc::clone(&outcomes),
            Arc::clone(&outcomes),
        );
        let turn = VibeAcpTurn::new(VibeAcpTurnOptions {
            workspace_root: "/ws".to_string(),
            mode: VibeAcpMode::AcceptEdits,
            fresh_prompt: "Go".to_string(),
            resume_prompt: "Go".to_string(),
            resume_session_id: None,
            handlers: recorder.clone(),
            approvals: None,
            on_awaiting_user: None,
            write: Arc::new(move |line: &str| {
                written.lock().unwrap().push(line.to_string());
                true
            }),
            on_turn_end: Box::new(move |result| {
                ended.lock().unwrap().push(json!(["end", {
                    "stopReason": result.stop_reason,
                    "sessionId": result.session_id,
                    "text": result.text,
                }]));
            }),
            on_failure: Box::new(move |failure| {
                failed.lock().unwrap().push(json!(["failure", {
                    "message": failure.message,
                    "promptSent": failure.prompt_sent,
                }]));
            }),
            clock: Arc::new(Ticks::default()),
            host: Host::new(Platform::Linux, Env::new(Platform::Linux), "/home", "/ws"),
        });
        writes
            .lock()
            .unwrap()
            .insert(0, turn.initial_line().to_string());
        if !case.before_prompt {
            turn.push("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"agentCapabilities\":{}}}\n");
            turn.push(
                "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"s1\",\"modes\":{\"currentModeId\":\"accept-edits\"}}}\n",
            );
        }
        for pieces in &case.chunks {
            turn.push(&build(pieces));
        }
        turn.flush();
        turn.run_microtasks();
        let got = digest_all(&json!({
            "writes": writes.lock().unwrap().clone(),
            "events": recorder.0.lock().unwrap().clone(),
            "outcomes": outcomes.lock().unwrap().clone(),
            "promptSent": turn.prompt_sent(),
            "text": turn.text(),
        }));
        report.check(|| format!("acp {}", case.name), got, digest_all(&case.out));
    }
    report.finish("vibe_limits");
}
