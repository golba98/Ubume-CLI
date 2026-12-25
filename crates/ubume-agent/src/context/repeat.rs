//! Reminders about repeated calls. Reference: `dsh-repeat-tool-reminder`, with the thresholds
//! and preview length of `dsh-base`.

use ubume_json::{Object, Value};
use ubume_text::js;

use crate::message::{ContentBlock, Message, MessageSource, Role};

const THRESHOLDS: [u32; 3] = [3, 5, 8];
const PREVIEW_CHARS: usize = 500;

const GENTLE: &str = "You are repeating the exact same tool call with identical arguments. \
    Carefully analyze the previous result before calling again: if the task is not complete, try \
    a different approach or different arguments instead of repeating the call.";

/// Counts how often in a row the same call was made.
#[derive(Debug, Default)]
pub struct RepeatReminder {
    last: Option<(String, String)>,
    count: u32,
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(record) => {
            let mut keys: Vec<&String> = record.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            let mut out = Object::new();
            for key in keys {
                // Assigning this key sets an object's prototype in JavaScript, so it vanishes.
                if key != "__proto__" {
                    out.insert(key.clone(), sorted(&record[key]));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

impl RepeatReminder {
    /// Takes one finished (or refused) call and returns the reminder its run length calls for.
    pub fn observe(&mut self, tool: &str, arguments: &Value) -> Option<Message> {
        let mut canonical = sorted(arguments);
        ubume_json::normalize(&mut canonical);
        let key = (tool.to_string(), ubume_json::stringify(&canonical));
        self.count = if self.last.as_ref() == Some(&key) {
            self.count + 1
        } else {
            1
        };
        let canonical = &self.last.insert(key).1;
        let count = self.count;
        if !THRESHOLDS.contains(&count) {
            return None;
        }
        let text = if count == THRESHOLDS[0] {
            GENTLE.to_string()
        } else {
            let length = js::utf16_len(canonical);
            let preview = if length <= PREVIEW_CHARS {
                canonical.clone()
            } else {
                format!(
                    "{}… (+{} more chars)",
                    js::slice(canonical, 0, PREVIEW_CHARS as i64),
                    length - PREVIEW_CHARS
                )
            };
            format!(
                "Repeated tool call detected:\n- tool: {tool}\n- consecutive_calls: {count}\n\
                 - arguments: {preview}\nThe repeated calls are not making progress. Do not call \
                 this tool with these exact arguments again. Inspect the latest result and \
                 choose a different action, different arguments, or finish the task if enough \
                 evidence has been gathered."
            )
        };
        let mut rest = Object::new();
        rest.insert("summary".into(), format!("{tool} × {count}").into());
        Some(Message::new(
            Role::User,
            vec![ContentBlock::text(text)],
            MessageSource::plugin("repeat-tool-reminder", Some("notice"), rest),
        ))
    }

    /// Starts over; the loop calls this when it takes a message from the person.
    pub fn reset(&mut self) {
        *self = RepeatReminder::default();
    }
}
