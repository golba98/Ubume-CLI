//! Counts the requests to the model and tells Ubume about each. Reference:
//! `ubume-local-harness-bridge.js` (`llm/stream`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use ubume_core::CancelToken;
use ubume_json::{Value, json};

use super::link::Link;
use crate::model::{ModelClient, ModelRequest};
use crate::stream::{FinishReason, LlmFailure, StreamChunk};

/// How many requests a session may make for one prompt.
const MAX_REQUESTS: u32 = 64;

/// A model whose requests are counted for each session.
pub struct Meter {
    model: Arc<dyn ModelClient>,
    link: Arc<Link>,
    /// Whether answers arrive in pieces.
    streaming: bool,
    counts: Mutex<HashMap<String, u32>>,
}

impl Meter {
    pub fn new(model: Arc<dyn ModelClient>, link: Arc<Link>, streaming: bool) -> Meter {
        Meter {
            model,
            link,
            streaming,
            counts: Mutex::default(),
        }
    }

    fn counts(&self) -> MutexGuard<'_, HashMap<String, u32>> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts counting from the beginning: the person has asked for something new.
    pub fn reset(&self, session: &str) {
        self.counts().remove(session);
    }
}

impl ModelClient for Meter {
    fn stream(
        &self,
        request: &ModelRequest,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(StreamChunk),
    ) {
        let session = request.session.as_deref().unwrap_or_default();
        let count = {
            let mut counts = self.counts();
            let count = counts.entry(session.to_string()).or_default();
            *count = count.saturating_add(1);
            *count
        };
        if count > MAX_REQUESTS {
            let failure = LlmFailure::new(
                "TASK_LIMIT",
                "Local task reached its 64-inference limit. Partial work is preserved.",
            );
            sink(StreamChunk::Finish {
                reason: FinishReason::Error { failure },
                replay_state: None,
            });
            return;
        }
        let started = Instant::now();
        let tell = |phase: &str, key: &str, value: Value| {
            let mut params = json!({ "sessionId": session, "phase": phase });
            params[key] = value;
            self.link.tell("harness.inference", params);
        };
        let elapsed = || Value::from(started.elapsed().as_secs_f64() * 1000.0);
        tell("start", "count", count.into());
        let mut first = true;
        self.model.stream(request, cancel, &mut |chunk| {
            let content = matches!(
                chunk,
                StreamChunk::TextDelta { .. }
                    | StreamChunk::ReasoningDelta { .. }
                    | StreamChunk::ToolCallDelta { .. }
            );
            if content && std::mem::take(&mut first) {
                let phase = if self.streaming {
                    "first-token"
                } else {
                    "response-ready"
                };
                tell(phase, "elapsedMs", elapsed());
            }
            sink(chunk);
        });
        // The harness stops listening to an answer that is cancelled.
        if !cancel.is_cancelled() {
            tell("end", "elapsedMs", elapsed());
        }
    }
}
