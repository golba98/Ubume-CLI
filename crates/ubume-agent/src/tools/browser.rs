//! The `browser_*` tools. Reference: `bin/ubume-local-browser-tools.js`.
//!
//! A tool checks its arguments and hands the call to whoever talks to the browser worker.
//! Whether an action is allowed is decided before a tool runs, by the loop.

use std::sync::Arc;

use ubume_core::CancelToken;
use ubume_core::computer_use::browser::tools::validate_browser_arguments;
use ubume_core::computer_use::types::BrowserToolName;
use ubume_json::{Object, Value, json, stringify};

use crate::message::{ContentBlock, ToolSchema};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

/// Carries out one call in the browser worker.
pub trait AskBrowser: Send + Sync {
    /// Returns the worker's reply, `{ ok, value }` or `{ ok, error }`, or why none came. It
    /// watches `cancel` and, as the reference does, still waits for the action to end. A
    /// session that does not own the browser is its to refuse.
    fn execute(
        &self,
        session_id: &str,
        call_id: &str,
        tool: BrowserToolName,
        arguments: &Object,
        cancel: &CancelToken,
    ) -> Result<Value, String>;
}

struct Browser {
    tool: BrowserToolName,
    schema: ToolSchema,
    asker: Arc<dyn AskBrowser>,
}

/// The fourteen browser tools.
pub fn browser_tools(asker: Arc<dyn AskBrowser>) -> Vec<Arc<dyn Tool>> {
    schemas()
        .into_iter()
        .map(|(tool, description, properties, required)| {
            let mut parameters = Object::new();
            parameters.insert("type".into(), "object".into());
            parameters.insert("properties".into(), properties);
            if let Some(required) = required {
                parameters.insert("required".into(), json!([required]));
            }
            Arc::new(Browser {
                tool,
                schema: ToolSchema {
                    name: tool.id().to_string(),
                    description: description.to_string(),
                    parameters,
                },
                asker: Arc::clone(&asker),
            }) as Arc<dyn Tool>
        })
        .collect()
}

/// A tool, its description, its arguments and the one it requires.
type Definition = (BrowserToolName, &'static str, Value, Option<&'static str>);

fn schemas() -> [Definition; 14] {
    use BrowserToolName::*;

    let string = |description: &str| json!({ "type": "string", "description": description });
    let element = string("Element reference from the latest browser inspection, for example e7.");
    let selector = string("CSS selector; advanced fallback only.");
    let visible = string("Exact visible text.");
    let deadline = json!({
        "type": "integer",
        "description": "Positive bounded deadline, at most 30000 milliseconds.",
    });
    let timed = || json!({ "timeoutMs": deadline });
    let target = |more: Value| {
        let mut properties = json!({
            "element": element,
            "role": string("Accessible role. Supply name with role."),
            "name": string("Exact accessible name, used with role."),
            "text": visible,
            "selector": selector,
            "index": {
                "type": "integer",
                "description": "One-based match index, only when selecting among duplicate targets.",
            },
        });
        if let (Some(properties), Value::Object(more)) = (properties.as_object_mut(), more) {
            // A repeated name, `text` for typing, keeps its place.
            properties.extend(more);
            if let Some(timeout) = properties.shift_remove("timeoutMs") {
                properties.insert("timeoutMs".into(), timeout);
            }
        }
        properties
    };

    [
        (
            BrowserOpen,
            "Open a reusable browser for this conversation. Use browser_inspect to obtain element references. Browser state is live-session-only.",
            json!({
                "url": string("Absolute HTTP(S) URL, or omit to open a blank page."),
                "mode": { "type": "string", "enum": ["auto", "headed", "headless"] },
                "timeoutMs": deadline,
            }),
            None,
        ),
        (
            BrowserNavigate,
            "Navigate the active browser page to an HTTP(S) URL, including localhost. Does not require a search API.",
            json!({
                "url": string("Absolute HTTP(S) URL. Localhost development is supported."),
                "timeoutMs": deadline,
            }),
            Some("url"),
        ),
        (
            BrowserInspect,
            "Inspect the page or a target section. Returns bounded semantic content and references, without raw HTML or form values. Reinspect after stale-reference errors.",
            target(timed()),
            None,
        ),
        (
            BrowserClick,
            "Click one browser element. Requires interaction permission. Use element references rather than brittle selectors.",
            target(timed()),
            None,
        ),
        (
            BrowserType,
            "Replace (default) or append text in an input, textarea, or contenteditable target. Does not submit; use browser_press or browser_click.",
            target(json!({
                "text": string("Text to enter. This value is excluded from Ubume display logs."),
                "append": { "type": "boolean" },
                "sensitive": {
                    "type": "boolean",
                    "description": "Mask this field and redact its value from observations.",
                },
                "timeoutMs": deadline,
            })),
            Some("text"),
        ),
        (
            BrowserPress,
            "Press a key or chord on a target or on the currently focused element. Requires interaction permission, including Enter submissions.",
            target(json!({
                "key": string("Key/chord, for example Enter, Escape, Tab, ArrowDown, Control+A."),
                "timeoutMs": deadline,
            })),
            Some("key"),
        ),
        (
            BrowserSelect,
            "Select native select options by value (default) or label. Requires interaction permission.",
            target(json!({
                "values": { "type": "array", "items": { "type": "string" } },
                "by": { "type": "string", "enum": ["value", "label"] },
                "timeoutMs": deadline,
            })),
            Some("values"),
        ),
        (
            BrowserScroll,
            "Scroll the page or an element in a direction, optionally by a pixel amount.",
            target(json!({
                "direction": { "type": "string", "enum": ["up", "down", "top", "bottom"] },
                "pixels": { "type": "integer" },
                "timeoutMs": deadline,
            })),
            Some("direction"),
        ),
        (BrowserBack, "Go back in browser history.", timed(), None),
        (
            BrowserForward,
            "Go forward in browser history.",
            timed(),
            None,
        ),
        (BrowserReload, "Reload the active page.", timed(), None),
        (
            BrowserScreenshot,
            "Capture the viewport or a target, masking sensitive fields. Vision models receive the image; text-only models receive artifact information.",
            target(timed()),
            None,
        ),
        (
            BrowserWait,
            "Bounded wait: supply exactly one of element, selector, text, loadState, or delayMs. Network idle is explicit and may time out on live applications.",
            json!({
                "element": element,
                "selector": selector,
                "text": visible,
                "loadState": { "type": "string", "enum": ["load", "domcontentloaded", "networkidle"] },
                "delayMs": { "type": "integer" },
                "timeoutMs": deadline,
            }),
            None,
        ),
        (
            BrowserClose,
            "Close the conversation browser and discard its cookies and element references.",
            json!({}),
            None,
        ),
    ]
}

/// JavaScript's `Boolean(value)` for a JSON value.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// A failure the harness keeps a code for.
fn failure(code: &str, message: impl Into<String>) -> ToolError {
    // The codes of the worker and its backend.
    const CODES: [&str; 17] = [
        "ABORTED",
        "BROWSER_AMBIGUOUS_TARGET",
        "BROWSER_CLOSED",
        "BROWSER_ELEMENT_NOT_FOUND",
        "BROWSER_INVALID_ARGUMENTS",
        "BROWSER_INVALID_URL",
        "BROWSER_LAUNCH_FAILED",
        "BROWSER_MODE_CONFLICT",
        "BROWSER_NAVIGATION_FAILED",
        "BROWSER_NETWORK_DENIED",
        "BROWSER_PERMISSION_DENIED",
        "BROWSER_STALE_REFERENCE",
        "BROWSER_TIMEOUT",
        "BROWSER_TLS_FAILED",
        "BROWSER_UNAVAILABLE",
        "BROWSER_UNSUPPORTED",
        "BROWSER_FAILED",
    ];
    let code = CODES
        .into_iter()
        .find(|known| *known == code)
        .unwrap_or("BROWSER_FAILED");
    ToolError::with_info("HarnessError", code, message)
}

fn invalid_output(tool: BrowserToolName, violation: &str) -> ToolError {
    ToolError::with_info(
        "ToolOutputError",
        "INVALID_TOOL_OUTPUT",
        format!(
            "tool \"{}\" returned invalid output: {violation}",
            tool.id()
        ),
    )
}

impl Tool for Browser {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        validate_browser_arguments(self.tool.id(), arguments)
            .map_err(|error| failure(error.code, error.message))?;
        if call.cancel.is_cancelled() {
            return Err(failure("ABORTED", "Browser action cancelled."));
        }
        let mut reply =
            self.asker
                .execute(&call.session.id, call.id, self.tool, arguments, call.cancel)?;
        if reply.get("ok") != Some(&Value::Bool(true)) {
            let said = |key: &str| {
                reply
                    .get("error")
                    .and_then(|error| error.get(key))
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
            };
            return Err(failure(
                said("code").unwrap_or("BROWSER_FAILED"),
                said("message").unwrap_or("Browser action failed."),
            ));
        }
        let Some(value) = reply
            .as_object_mut()
            .and_then(|reply| reply.remove("value"))
        else {
            return Err(invalid_output(self.tool, "value is not lossless JSON"));
        };
        if !value.is_object() {
            return Err(invalid_output(self.tool, "\"value\" must be an object"));
        }
        let mut content = vec![ContentBlock::text(stringify(&value))];
        if call.session.vision
            && let Some(image) = value.get("image").filter(|image| is_truthy(image))
        {
            content.push(ContentBlock::Image {
                attachment: image.clone(),
            });
        }
        let mut meta = Object::new();
        if let Some(summary) = value.get("summary") {
            meta.insert("browserSummary".into(), summary.clone());
        }
        Ok(ToolOutput {
            content,
            meta: Some(Value::Object(meta)),
            ..ToolOutput::default()
        })
    }
}
