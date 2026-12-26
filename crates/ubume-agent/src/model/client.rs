//! The model client: picks the path a request takes and ends every answer exactly once.

use std::sync::Arc;
use std::time::Duration;

use ubume_core::CancelToken;
use ubume_core::http::{HttpClient, Request};

use super::guard::{Guard, Stop};
use super::history::PROVIDER;
use super::{ImageSource, ModelClient, ModelRequest, anthropic, chat, openai};
use crate::config::ModelConfig;
use crate::stream::{FinishReason, LlmFailure, StreamChunk};
use ubume_core::provider_runtime::local_harness::config::HarnessProtocol;

/// The longest silence between two pieces of a streamed answer.
const IDLE_LIMIT: Duration = Duration::from_secs(300);
/// The longest a request of the client's own may take, body included.
const REQUEST_LIMIT: Duration = Duration::from_secs(300);

const USER_AGENT: &str = concat!("ubume/", env!("CARGO_PKG_VERSION"));

/// A model on a Local server.
pub struct LocalModel {
    pub(super) config: ModelConfig,
    pub(super) http: Arc<dyn HttpClient>,
    pub(super) images: Arc<dyn ImageSource>,
    pub(super) idle_limit: Duration,
    pub(super) request_limit: Duration,
}

impl LocalModel {
    pub fn new(
        config: ModelConfig,
        http: Arc<dyn HttpClient>,
        images: Arc<dyn ImageSource>,
    ) -> LocalModel {
        LocalModel {
            config,
            http,
            images,
            idle_limit: IDLE_LIMIT,
            request_limit: REQUEST_LIMIT,
        }
    }

    /// A JSON request to the server, with the headers every path sends.
    pub(super) fn post(&self, url: &str, headers: &[(&str, &str)], body: String) -> Request {
        let request = Request::post(url)
            .header("content-type", "application/json")
            .header("user-agent", USER_AGENT);
        headers
            .iter()
            .fold(request, |request, (name, value)| {
                request.header(name, value)
            })
            .body(body)
    }

    /// The checks `dsh-llm-pi-ai` makes before it sends anything.
    fn serves(&self, request: &ModelRequest) -> Result<(), LlmFailure> {
        if request.model != self.config.model {
            return Err(LlmFailure::new(
                "UNKNOWN_MODEL",
                format!(
                    "pi-ai provider \"{PROVIDER}\" has no configured model \"{}\"",
                    request.model
                ),
            ));
        }
        if self.config.api_key.is_empty() {
            return Err(LlmFailure::new(
                "MISSING_CREDENTIAL",
                format!(
                    "llm-pi-ai: no credential for provider route \"{PROVIDER}\"; its profile resolves UBUME_DSH_API_KEY, which is not set — store UBUME_DSH_API_KEY through the credentials service (the web Models page writes it) or export it, and remove apiKeyEnv only if this provider should authenticate from pi-ai's own environment discovery"
                ),
            ));
        }
        Ok(())
    }
}

impl ModelClient for LocalModel {
    fn stream(
        &self,
        request: &ModelRequest,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(StreamChunk),
    ) {
        let mut guard = Guard::new(&request.tools, sink);
        // A model without streaming or without tools is asked by the client of its own, over the
        // completions protocol whatever the configured one.
        let own = !self.config.streaming || !self.config.tools;
        let result = if own {
            chat::answer(self, request, cancel, &mut guard)
        } else if let Err(failure) = self.serves(request) {
            guard.push(StreamChunk::Finish {
                reason: FinishReason::Error { failure },
                replay_state: None,
            })
        } else {
            match self.config.protocol {
                HarnessProtocol::OpenaiCompletions => {
                    openai::answer(self, request, cancel, &mut guard)
                }
                HarnessProtocol::AnthropicMessages => {
                    anthropic::answer(self, request, cancel, &mut guard)
                }
            }
        };
        if guard.finished {
            return;
        }
        match result {
            Ok(()) => guard.fail(
                "TRANSPORT",
                "Local stream disconnected without a terminal finish.",
            ),
            Err(Stop::Done) => {}
            Err(Stop::Thrown(_)) if cancel.is_cancelled() => {
                guard.finish(FinishReason::Aborted { failure: None });
            }
            Err(Stop::Thrown(message)) => {
                let code = if self.config.streaming {
                    "INVALID_TOOL_CALL"
                } else {
                    "LOCAL_PROTOCOL"
                };
                guard.fail(code, &message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use ubume_core::http::SystemHttp;
    use ubume_core::provider_runtime::local_harness::config::HarnessThinking;
    use ubume_testkit::{LoopbackResponse, LoopbackServer};

    use super::super::RequestImage;
    use super::*;

    struct NoPictures;

    impl ImageSource for NoPictures {
        fn load(&self, _: &ubume_json::Value) -> Result<RequestImage, String> {
            Err("no pictures here".into())
        }
    }

    /// The chunks of an answer from `server`, with limits of `limit`.
    fn ask(
        server: &LoopbackServer,
        protocol: HarnessProtocol,
        tools: bool,
        limit: Duration,
    ) -> Vec<StreamChunk> {
        let config = ModelConfig {
            protocol,
            base_url: server.url().to_string(),
            api_key: "key".into(),
            model: "fixture".into(),
            context_window: 32_000,
            max_tokens: 4096,
            streaming: true,
            tools,
            vision: false,
            reasoning_effort: None,
            thinking: HarnessThinking::Adaptive,
        };
        let mut client = LocalModel::new(config, Arc::new(SystemHttp), Arc::new(NoPictures));
        client.idle_limit = limit;
        client.request_limit = limit;
        let request = ModelRequest {
            provider: PROVIDER.into(),
            model: "fixture".into(),
            system: None,
            messages: Vec::new(),
            tools: Vec::new(),
            max_tokens: None,
            purpose: None,
            session: None,
        };
        let mut chunks = Vec::new();
        client.stream(&request, &CancelToken::new(), &mut |chunk| {
            chunks.push(chunk)
        });
        chunks
    }

    fn failure(code: &str, message: &str) -> StreamChunk {
        StreamChunk::Finish {
            reason: FinishReason::Error {
                failure: LlmFailure::new(code, message),
            },
            replay_state: None,
        }
    }

    fn silence_after(pieces: &'static [&'static str], gap: Duration) -> LoopbackServer {
        LoopbackServer::start(move |_| {
            LoopbackResponse::stream("text/event-stream", pieces, gap).then_stall()
        })
    }

    const TEXT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n";

    #[test]
    fn a_silent_stream_ends_after_the_idle_limit_with_only_the_finish() {
        let server = silence_after(&[TEXT], Duration::ZERO);
        let chunks = ask(
            &server,
            HarnessProtocol::OpenaiCompletions,
            true,
            Duration::from_millis(300),
        );
        assert_eq!(chunks.len(), 3, "{chunks:?}");
        assert_eq!(
            chunks.last(),
            Some(&failure("TIMEOUT", "pi-ai stream idle timeout after 300ms"))
        );
    }

    #[test]
    fn each_chunk_starts_the_idle_limit_anew() {
        let server = silence_after(&[TEXT, TEXT, TEXT, TEXT], Duration::from_millis(500));
        let started = Instant::now();
        let chunks = ask(
            &server,
            HarnessProtocol::OpenaiCompletions,
            true,
            Duration::from_millis(1700),
        );
        // A block start, four deltas and the finish, after more than one limit of waiting.
        assert_eq!(chunks.len(), 6, "{chunks:?}");
        assert!(started.elapsed() >= Duration::from_millis(3500));
    }

    #[test]
    fn a_silent_anthropic_stream_ends_after_the_idle_limit() {
        let server = silence_after(&[], Duration::ZERO);
        let chunks = ask(
            &server,
            HarnessProtocol::AnthropicMessages,
            true,
            Duration::from_millis(200),
        );
        assert_eq!(
            chunks,
            [failure("TIMEOUT", "pi-ai stream idle timeout after 200ms")]
        );
    }

    #[test]
    fn the_whole_request_limit_holds_however_often_the_server_speaks() {
        let server = silence_after(
            &[TEXT, TEXT, TEXT, TEXT, TEXT, TEXT],
            Duration::from_millis(100),
        );
        let chunks = ask(
            &server,
            HarnessProtocol::OpenaiCompletions,
            false,
            Duration::from_millis(350),
        );
        assert_eq!(
            chunks.last(),
            Some(&failure(
                "INVALID_TOOL_CALL",
                "Local JSON completion timed out."
            ))
        );
        assert!(chunks.len() < 8, "{chunks:?}");
    }
}
