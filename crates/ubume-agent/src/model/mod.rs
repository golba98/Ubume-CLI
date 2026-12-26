//! Asks the model server for an answer. References: `bin/ubume-local-llm-policy.js`,
//! `dsh-llm-pi-ai` and `@earendil-works/pi-ai`.

mod anthropic;
mod chat;
mod client;
mod failure;
mod guard;
mod history;
mod images;
mod openai;
mod partial_json;
mod pi;
pub mod retry;
pub(crate) mod sse;
mod wire;

pub use client::LocalModel;

use ubume_core::CancelToken;
use ubume_json::Value;

use crate::message::{Message, ToolSchema};
use crate::stream::StreamChunk;

/// What a request is for, when it is not a step of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Compaction,
}

/// One request to a model.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    pub provider: String,
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSchema>,
    pub max_tokens: Option<u64>,
    pub purpose: Option<Purpose>,
    /// The session the request belongs to; OpenAI's own server keeps its cache by it.
    pub session: Option<String>,
}

/// A picture in the size and format a model server accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestImage {
    /// Such as `image/png`.
    pub media_type: String,
    pub data: Vec<u8>,
}

/// Finds the pictures a conversation refers to.
pub trait ImageSource: Send + Sync {
    /// The picture that the `attachment` of a [`crate::message::ContentBlock::Image`] names.
    fn load(&self, attachment: &Value) -> Result<RequestImage, String>;
}

/// A connection to a model.
pub trait ModelClient: Send + Sync {
    /// Asks for one answer and hands its pieces to `sink` as they arrive. The last piece is a
    /// [`StreamChunk::Finish`], and there is exactly one: a failure or a cancellation is its
    /// reason. A tool call is handed over whole only after the answer finished well, so nothing
    /// runs because of an answer that broke off.
    fn stream(
        &self,
        request: &ModelRequest,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(StreamChunk),
    );
}
