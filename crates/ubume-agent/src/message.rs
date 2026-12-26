//! Conversation messages, as the harness keeps them in a session and sends them to a model.
//! Reference: `dsh-llm` `types.ts` and `message.ts`.

use serde::{Deserialize, Serialize};
use ubume_json::{Object, Value, json};

/// One part of a message. Serializes as the harness writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    /// A stored picture, named by its attachment record.
    Image {
        attachment: Value,
    },
    ToolCall {
        id: String,
        name: String,
        /// The arguments as JSON text.
        arguments: String,
    },
    ToolResult {
        tool_call_id: String,
        content: Vec<ContentBlock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
    },
}

impl ContentBlock {
    /// A text part.
    pub fn text(text: impl Into<String>) -> ContentBlock {
        ContentBlock::Text { text: text.into() }
    }

    /// The name the harness gives this kind of part.
    pub fn kind(&self) -> &'static str {
        match self {
            ContentBlock::Text { .. } => "text",
            ContentBlock::Reasoning { .. } => "reasoning",
            ContentBlock::Image { .. } => "image",
            ContentBlock::ToolCall { .. } => "tool-call",
            ContentBlock::ToolResult { .. } => "tool-result",
        }
    }
}

ubume_core::string_enum! {
    /// Whose message it is.
    pub enum Role {
        System = "system",
        User = "user",
        Assistant = "assistant",
    }
}

/// Where a message came from.
#[derive(Debug, Clone, PartialEq)]
pub enum MessageSource {
    /// The person, or Ubume on their behalf.
    User,
    /// A model's answer. `replay_state` is what the client that received it needs to send it
    /// back in the same form.
    Model {
        provider: String,
        model: String,
        replay_state: Option<Value>,
    },
    /// The result of a tool call.
    Tool { call_id: String },
    /// Text the runtime added: notices, context and messages between agents. The record is kept
    /// as it is, `kind` included.
    Other(Object),
}

impl MessageSource {
    /// The source of text a harness plugin adds. `form` says how it reads (`notice`,
    /// `instructions`, `snapshot`, …) and `rest` holds the fields that go with the form.
    pub fn plugin(plugin: &str, form: Option<&str>, rest: Object) -> MessageSource {
        let mut record = Object::new();
        record.insert("kind".into(), "plugin".into());
        record.insert("plugin".into(), plugin.into());
        if let Some(form) = form {
            record.insert("form".into(), form.into());
        }
        record.extend(rest);
        MessageSource::Other(record)
    }

    /// The source as the harness writes it.
    pub fn to_value(&self) -> Value {
        match self {
            MessageSource::User => json!({ "kind": "user" }),
            MessageSource::Model {
                provider,
                model,
                replay_state,
            } => {
                let mut record = Object::new();
                record.insert("kind".into(), "model".into());
                record.insert("provider".into(), provider.as_str().into());
                record.insert("model".into(), model.as_str().into());
                if let Some(state) = replay_state {
                    record.insert("replayState".into(), state.clone());
                }
                Value::Object(record)
            }
            MessageSource::Tool { call_id } => json!({ "kind": "tool", "callId": call_id }),
            MessageSource::Other(record) => Value::Object(record.clone()),
        }
    }

    /// Reads a source; a record without the fields its kind needs is refused.
    pub fn from_value(value: &Value) -> Result<MessageSource, String> {
        let record = value
            .as_object()
            .ok_or("a message source must be an object")?;
        let text = |key: &str| {
            record
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("a message source needs \"{key}\""))
        };
        Ok(match text("kind")?.as_str() {
            "user" => MessageSource::User,
            "model" => MessageSource::Model {
                provider: text("provider")?,
                model: text("model")?,
                replay_state: record.get("replayState").cloned(),
            },
            "tool" => MessageSource::Tool {
                call_id: text("callId")?,
            },
            _ => MessageSource::Other(record.clone()),
        })
    }
}

/// One message of a conversation.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: String,
    pub role: Role,
    pub content: Vec<ContentBlock>,
    pub source: MessageSource,
}

impl Message {
    /// A new message with an id of its own.
    pub fn new(role: Role, content: Vec<ContentBlock>, source: MessageSource) -> Message {
        Message {
            id: uuid::Uuid::new_v4().to_string(),
            role,
            content,
            source,
        }
    }

    /// The result of the tool call `call_id`.
    pub fn tool_result(call_id: &str, content: Vec<ContentBlock>, is_error: bool) -> Message {
        Message::new(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_call_id: call_id.to_string(),
                content,
                is_error: Some(is_error),
            }],
            MessageSource::Tool {
                call_id: call_id.to_string(),
            },
        )
    }

    /// The message as the harness writes it. The order of its keys depends on which of the
    /// harness's constructors makes such a message.
    pub fn to_value(&self) -> Value {
        let content = ubume_json::to_value(&self.content).unwrap_or(Value::Null);
        let source = self.source.to_value();
        let role = Value::from(self.role.id());
        let id = Value::from(self.id.as_str());
        let fields = match (&self.source, self.role) {
            (MessageSource::Tool { .. }, _) => [
                ("source", source),
                ("content", content),
                ("role", role),
                ("id", id),
            ],
            (_, Role::User) => [
                ("content", content),
                ("source", source),
                ("role", role),
                ("id", id),
            ],
            _ => [
                ("role", role),
                ("content", content),
                ("source", source),
                ("id", id),
            ],
        };
        Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    /// Reads a message; anything the harness would not have written is refused.
    pub fn from_value(value: &Value) -> Result<Message, String> {
        let field = |key: &str| {
            value
                .get(key)
                .ok_or_else(|| format!("a message needs \"{key}\""))
        };
        let text = |key: &str| {
            field(key)?
                .as_str()
                .ok_or_else(|| format!("a message's \"{key}\" must be a string"))
        };
        let role = text("role")?;
        Ok(Message {
            id: text("id")?.to_string(),
            role: Role::from_id(role).ok_or_else(|| format!("unknown message role \"{role}\""))?,
            content: serde_json::from_value(field("content")?.clone())
                .map_err(|error| format!("a message's content is malformed: {error}"))?,
            source: MessageSource::from_value(field("source")?)?,
        })
    }
}

/// A tool as it is offered to a model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    /// The JSON Schema of the arguments.
    pub parameters: Object,
}
