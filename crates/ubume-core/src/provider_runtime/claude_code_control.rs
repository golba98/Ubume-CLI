//! Claude Code's stream-json control protocol, as far as Ubume speaks it: a host with no
//! tools, no MCP servers and no hooks that keeps no session and is never sent a user
//! message. Usage asks it for `get_usage`, discovery for the models in the answer to
//! `initialize`.

use ubume_json::{Object, Value, json};

/// The arguments that start Claude Code as such a host. Only control requests are sent.
pub const CLAUDE_CONTROL_ARGS: [&str; 12] = [
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--no-session-persistence",
    "--strict-mcp-config",
    "--tools",
    "",
    "--settings",
    r#"{"disableAllHooks":true}"#,
];

/// One control request as a stream-json line.
pub(crate) fn control_line(request_id: &str, request: Value) -> String {
    let message =
        json!({ "type": "control_request", "request_id": request_id, "request": request });
    format!("{}\n", ubume_json::stringify(&message))
}

/// The request every exchange starts with.
pub(crate) fn initialize_line() -> String {
    control_line("ubume-init", json!({ "subtype": "initialize" }))
}

/// The `response` record of a control response line; `None` for any other line.
pub(crate) fn control_response(line: &str) -> Option<Object> {
    let Ok(Value::Object(mut message)) = ubume_json::parse(line) else {
        return None;
    };
    if message.get("type").and_then(Value::as_str) != Some("control_response") {
        return None;
    }
    match message.remove("response") {
        Some(Value::Object(response)) => Some(response),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_requests_are_written_as_the_reference_writes_them() {
        assert_eq!(
            initialize_line(),
            "{\"type\":\"control_request\",\"request_id\":\"ubume-init\",\"request\":{\"subtype\":\"initialize\"}}\n"
        );
        assert_eq!(
            control_line(
                "ubume-usage",
                json!({ "subtype": "get_usage", "skip_behaviors": true })
            ),
            "{\"type\":\"control_request\",\"request_id\":\"ubume-usage\",\"request\":{\"subtype\":\"get_usage\",\"skip_behaviors\":true}}\n"
        );
    }
}
