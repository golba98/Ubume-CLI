//! The model server of a replay: gives the scripted answers and keeps the requests.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use ubume_testkit::{LoopbackRequest, LoopbackResponse, LoopbackServer};

use crate::runtime::PATIENCE;
use crate::scenario::{Protocol, Response};

/// Holds back the answers with `hold`: how many wait here now, and how many may still go.
#[derive(Default)]
pub struct Gate {
    counts: Mutex<(usize, usize)>,
    changed: Condvar,
}

impl Gate {
    /// Waits until the answer may go, or until the replay has given up.
    fn hold(&self) {
        let mut counts = self.counts.lock().unwrap();
        counts.0 += 1;
        self.changed.notify_all();
        let (mut counts, _) = self
            .changed
            .wait_timeout_while(counts, PATIENCE, |(_, free)| *free == 0)
            .unwrap();
        counts.0 -= 1;
        counts.1 = counts.1.saturating_sub(1);
    }

    /// Returns when a request waits for its answer.
    pub fn wait_until_asked(&self) {
        let counts = self.counts.lock().unwrap();
        let (_counts, waited) = self
            .changed
            .wait_timeout_while(counts, PATIENCE, |(held, _)| *held == 0)
            .unwrap();
        assert!(!waited.timed_out(), "the model is not asked");
    }

    /// Lets one answer go.
    pub fn release(&self) {
        self.counts.lock().unwrap().1 += 1;
        self.changed.notify_all();
    }
}

/// Starts a server for `responses`. A request that no answer fits gets the status 418, which
/// no runtime tries again.
pub fn start(protocol: Protocol, responses: Vec<Response>, gate: Arc<Gate>) -> LoopbackServer {
    let given = Arc::new(Mutex::new(vec![false; responses.len()]));
    LoopbackServer::start(move |request| {
        let body = request.body_text();
        let fits = |response: &Response| {
            response.when.iter().all(|text| body.contains(text))
                && !response.without.iter().any(|text| body.contains(text))
        };
        let chosen = {
            let mut given = given.lock().unwrap();
            let chosen = responses
                .iter()
                .enumerate()
                .position(|(index, response)| !given[index] && fits(response));
            if let Some(index) = chosen {
                given[index] = !responses[index].repeat;
            }
            chosen
        };
        match chosen {
            Some(index) => {
                if responses[index].hold {
                    gate.hold();
                }
                std::thread::sleep(Duration::from_millis(responses[index].delay));
                answer(protocol, index, &responses[index])
            }
            None => LoopbackResponse::json(
                418,
                &json!({ "error": { "message": "The scenario has no answer for this request." } }),
            ),
        }
    })
}

fn answer(protocol: Protocol, index: usize, response: &Response) -> LoopbackResponse {
    let pieces = match (&response.stream, &response.text, &response.calls) {
        (Some(pieces), _, _) => pieces.clone(),
        (None, Some(text), _) => vec![
            delta(json!({ "role": "assistant", "content": text }), Value::Null),
            delta(json!({}), "stop".into()),
            usage(response),
        ],
        (None, None, Some(calls)) => {
            let calls: Vec<Value> = calls
                .iter()
                .enumerate()
                .map(|(place, (name, arguments))| {
                    json!({
                        "index": place,
                        "id": format!("call_{}_{}", index + 1, place + 1),
                        "type": "function",
                        "function": { "name": name, "arguments": arguments.to_string() },
                    })
                })
                .collect();
            vec![
                delta(
                    json!({ "role": "assistant", "tool_calls": calls }),
                    Value::Null,
                ),
                delta(json!({}), "tool_calls".into()),
                usage(response),
            ]
        }
        (None, None, None) => {
            let status = response.status.unwrap_or(200);
            let mut answer = match &response.body {
                Some(body) => LoopbackResponse::json(status, body),
                None => LoopbackResponse::status(status),
            };
            for (name, value) in &response.headers {
                answer = answer.header(name, value);
            }
            return answer;
        }
    };
    let mut frames: Vec<String> = pieces
        .iter()
        .map(|piece| match protocol {
            Protocol::Openai => format!("data: {piece}\n\n"),
            Protocol::Anthropic => {
                let kind = piece["type"].as_str().unwrap_or_default();
                format!("event: {kind}\ndata: {piece}\n\n")
            }
        })
        .collect();
    if protocol == Protocol::Openai && response.ending.is_none() {
        frames.push("data: [DONE]\n\n".into());
    }
    let stream = LoopbackResponse::stream("text/event-stream", frames, Duration::ZERO);
    match response.ending.as_deref() {
        None => stream,
        Some("drop") => stream.then_drop(),
        Some("stall") => stream.then_stall(),
        Some(other) => panic!("no such ending: {other}"),
    }
}

fn delta(delta: Value, finish: Value) -> Value {
    json!({ "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
}

fn usage(response: &Response) -> Value {
    let (sent, answered) = response.usage.unwrap_or((100, 5));
    json!({
        "choices": [],
        "usage": {
            "prompt_tokens": sent,
            "completion_tokens": answered,
            "total_tokens": sent + answered,
        },
    })
}

/// The headers a model server acts on.
const HEADERS: [&str; 6] = [
    "authorization",
    "x-api-key",
    "anthropic-version",
    "anthropic-beta",
    "content-type",
    "accept",
];

/// A request as it is recorded.
pub fn record(request: &LoopbackRequest) -> Value {
    let headers: serde_json::Map<String, Value> = HEADERS
        .iter()
        .filter_map(|name| Some(((*name).to_string(), request.header(name)?.into())))
        .collect();
    json!({
        "method": request.method,
        "path": request.path,
        "headers": headers,
        "body": request.json(),
    })
}
