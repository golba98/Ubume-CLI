//! The browser tools' argument rules and display text, as the Node tool definitions
//! (`bin/ubume-local-browser-tools.js`) state them. The harness bridge applies the same
//! rules on its side; Ubume applies them again before it grants or runs a browser action.

use std::sync::LazyLock;

use regex::Regex;
use ubume_json::{Object, Value};
use ubume_text::js;

/// The type a browser tool argument must have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    String,
    Integer,
    Boolean,
    /// A list of strings.
    Strings,
}

/// One declared argument: its name, type, allowed values and whether it is required.
#[derive(Debug, Clone, Copy)]
struct Param {
    name: &'static str,
    kind: Kind,
    choices: Option<&'static [&'static str]>,
    required: bool,
}

const fn param(name: &'static str, kind: Kind) -> Param {
    Param {
        name,
        kind,
        choices: None,
        required: false,
    }
}

const fn required(name: &'static str, kind: Kind) -> Param {
    Param {
        name,
        kind,
        choices: None,
        required: true,
    }
}

const fn choice(name: &'static str, choices: &'static [&'static str], required: bool) -> Param {
    Param {
        name,
        kind: Kind::String,
        choices: Some(choices),
        required,
    }
}

const TARGET: [Param; 6] = [
    param("element", Kind::String),
    param("role", Kind::String),
    param("name", Kind::String),
    param("text", Kind::String),
    param("selector", Kind::String),
    param("index", Kind::Integer),
];

const DEADLINE: Param = param("timeoutMs", Kind::Integer);

/// The browser tools in declaration order, with their arguments.
static SPECS: LazyLock<Vec<(&'static str, Vec<Param>)>> = LazyLock::new(|| {
    let target = |extra: &[Param]| {
        let mut params = TARGET.to_vec();
        params.extend_from_slice(extra);
        params
    };
    vec![
        (
            "browser_open",
            vec![
                param("url", Kind::String),
                choice("mode", &["auto", "headed", "headless"], false),
                DEADLINE,
            ],
        ),
        (
            "browser_navigate",
            vec![required("url", Kind::String), DEADLINE],
        ),
        ("browser_inspect", target(&[DEADLINE])),
        ("browser_click", target(&[DEADLINE])),
        (
            // The typed text replaces the target's `text` in place, keeping its position.
            "browser_type",
            target(&[
                param("append", Kind::Boolean),
                param("sensitive", Kind::Boolean),
                DEADLINE,
            ])
            .into_iter()
            .map(|p| {
                if p.name == "text" {
                    required("text", Kind::String)
                } else {
                    p
                }
            })
            .collect(),
        ),
        (
            "browser_press",
            target(&[required("key", Kind::String), DEADLINE]),
        ),
        (
            "browser_select",
            target(&[
                required("values", Kind::Strings),
                choice("by", &["value", "label"], false),
                DEADLINE,
            ]),
        ),
        (
            "browser_scroll",
            target(&[
                choice("direction", &["up", "down", "top", "bottom"], true),
                param("pixels", Kind::Integer),
                DEADLINE,
            ]),
        ),
        ("browser_back", vec![DEADLINE]),
        ("browser_forward", vec![DEADLINE]),
        ("browser_reload", vec![DEADLINE]),
        ("browser_screenshot", target(&[DEADLINE])),
        (
            "browser_wait",
            vec![
                param("element", Kind::String),
                param("selector", Kind::String),
                param("text", Kind::String),
                choice(
                    "loadState",
                    &["load", "domcontentloaded", "networkidle"],
                    false,
                ),
                param("delayMs", Kind::Integer),
                DEADLINE,
            ],
        ),
        ("browser_close", vec![]),
    ]
});

/// The browser tools that act on a page and so need interaction permission.
pub const BROWSER_INTERACTIONS: [&str; 4] = [
    "browser_click",
    "browser_type",
    "browser_press",
    "browser_select",
];

/// Whether `tool` is one of the browser interactions that need permission.
pub fn is_browser_interaction(tool: &str) -> bool {
    BROWSER_INTERACTIONS.contains(&tool)
}

fn spec(tool: &str) -> Option<&'static [Param]> {
    SPECS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, params)| params.as_slice())
}

/// The names of the browser tools, in declaration order.
pub fn browser_tool_names() -> Vec<&'static str> {
    SPECS.iter().map(|(name, _)| *name).collect()
}

/// Whether `name` is one of the browser tools.
pub fn is_browser_tool(name: &str) -> bool {
    spec(name).is_some()
}

/// Why a browser call was refused before it reached a browser: an error code, such as
/// `BROWSER_INVALID_ARGUMENTS`, `BROWSER_UNSUPPORTED` or `BROWSER_INVALID_URL`, and its
/// message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserToolError {
    pub code: &'static str,
    pub message: String,
}

fn invalid(message: &str) -> BrowserToolError {
    BrowserToolError {
        code: "BROWSER_INVALID_ARGUMENTS",
        message: message.to_string(),
    }
}

/// A JSON number that is finite, not negative zero and whole: what the tool schemas accept
/// as an integer.
fn is_integer(value: &Value) -> bool {
    value.as_f64().is_some_and(|number| {
        number.is_finite() && number.fract() == 0.0 && !(number == 0.0 && number.is_sign_negative())
    })
}

/// The schema violations of one value against its declared parameter.
fn violations(param: &Param, value: &Value) -> Vec<String> {
    let path = param.name;
    match param.kind {
        Kind::String => match value.as_str() {
            None => vec![format!("\"{path}\" must be a string")],
            Some(text) => match param.choices {
                Some(choices) if !choices.contains(&text) => {
                    let allowed = Value::Array(choices.iter().map(|c| Value::from(*c)).collect());
                    vec![format!(
                        "\"{path}\" must be one of {}",
                        ubume_json::stringify(&allowed)
                    )]
                }
                _ => Vec::new(),
            },
        },
        Kind::Integer => {
            if is_integer(value) {
                Vec::new()
            } else {
                vec![format!("\"{path}\" must be an integer")]
            }
        }
        Kind::Boolean => {
            if value.is_boolean() {
                Vec::new()
            } else {
                vec![format!("\"{path}\" must be a boolean")]
            }
        }
        Kind::Strings => match value.as_array() {
            None => vec![format!("\"{path}\" must be an array")],
            Some(items) => items
                .iter()
                .enumerate()
                .filter(|(_, item)| !item.is_string())
                .map(|(index, _)| format!("\"{path}[{index}]\" must be a string"))
                .collect(),
        },
    }
}

/// The schema violations of a call's arguments, in the order the harness's validator walks
/// them: missing required arguments first, then each declared argument in turn.
fn schema_violations(params: &[Param], args: &Object) -> Vec<String> {
    let mut found: Vec<String> = params
        .iter()
        .filter(|param| param.required && !args.contains_key(param.name))
        .map(|param| format!("missing required property \"{}\"", param.name))
        .collect();
    for param in params {
        if let Some(value) = args.get(param.name) {
            found.extend(violations(param, value));
        }
    }
    found
}

static ELEMENT_REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^e[1-9][0-9]*$").expect("a valid pattern"));

static KEY_CHORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:Control|ControlOrMeta|Meta|Alt|Shift)\+)*(?:[A-Za-z0-9]|Enter|Escape|Tab|Backspace|Delete|Space|ArrowUp|ArrowDown|ArrowLeft|ArrowRight|Home|End|PageUp|PageDown|Insert|F(?:[1-9]|1[0-2]))$",
    )
    .expect("a valid pattern")
});

fn number(args: &Object, key: &str) -> Option<f64> {
    args.get(key).and_then(Value::as_f64)
}

fn outside(value: Option<f64>, low: f64, high: f64) -> bool {
    value.is_some_and(|value| value < low || value > high)
}

/// The full admission check of one browser call: the tool must exist and the arguments must
/// match its schema, carry no unknown keys, keep every string non-empty and within its size
/// limit, keep numbers in range, and name exactly one target or wait condition.
pub fn validate_browser_arguments(tool: &str, args: &Object) -> Result<(), BrowserToolError> {
    let Some(params) = spec(tool) else {
        return Err(BrowserToolError {
            code: "BROWSER_UNSUPPORTED",
            message: "Unsupported browser operation.".to_string(),
        });
    };
    let errors = schema_violations(params, args);
    if !errors.is_empty() {
        return Err(invalid(&format!(
            "Invalid browser arguments: {}",
            errors.join("; ")
        )));
    }
    let declared = |key: &str| params.iter().any(|param| param.name == key);
    if args.keys().any(|key| !declared(key)) {
        return Err(invalid("Unknown browser argument."));
    }
    for (key, value) in args {
        let Some(text) = value.as_str() else {
            continue;
        };
        let typing = tool == "browser_type" && key == "text";
        let limit = if typing { 16_384 } else { 2_048 };
        if js::utf16_len(text) > limit || (js::trim(text).is_empty() && !typing) {
            return Err(invalid(
                "Browser strings must be non-empty and within their size limits.",
            ));
        }
    }
    if outside(number(args, "timeoutMs"), 1.0, 30_000.0) {
        return Err(invalid("timeoutMs must be between 1 and 30000."));
    }
    if outside(number(args, "index"), 1.0, 100.0) {
        return Err(invalid("index must be between 1 and 100."));
    }
    if outside(number(args, "pixels"), 1.0, 10_000.0) {
        return Err(invalid("pixels must be between 1 and 10000."));
    }
    if let Some(values) = args.get("values").and_then(Value::as_array)
        && (values.is_empty()
            || values.len() > 100
            || values.iter().any(|value| {
                value
                    .as_str()
                    .is_some_and(|text| js::utf16_len(text) > 2_048)
            }))
    {
        return Err(invalid("Provide between 1 and 100 bounded select options."));
    }
    let present = |key: &str| args.contains_key(key);
    if tool == "browser_wait" {
        let conditions = ["element", "selector", "text", "loadState", "delayMs"]
            .into_iter()
            .filter(|key| present(key))
            .count();
        if conditions != 1 {
            return Err(invalid("Provide exactly one wait condition."));
        }
        if outside(number(args, "delayMs"), 1.0, 5_000.0) {
            return Err(invalid("delayMs must be between 1 and 5000."));
        }
    } else if declared("element") {
        let mut keys = vec!["element", "role", "selector"];
        if tool != "browser_type" {
            keys.push("text");
        }
        let count = keys.into_iter().filter(|key| present(key)).count();
        if present("role") != present("name") {
            return Err(invalid("role and name must be supplied together."));
        }
        let needs_target = ["browser_click", "browser_type", "browser_select"].contains(&tool);
        if count > 1 || (count == 0 && needs_target) {
            return Err(invalid("Provide exactly one target for this action."));
        }
        if present("index") && (count == 0 || present("element")) {
            return Err(invalid("index requires a role, text, or selector target."));
        }
    }
    if let Some(element) = args.get("element").and_then(Value::as_str)
        && !ELEMENT_REFERENCE.is_match(element)
    {
        return Err(invalid(
            "element must be an inspection reference such as e7.",
        ));
    }
    if let Some(selector) = args.get("selector").and_then(Value::as_str)
        && js::trim(selector).is_empty()
    {
        return Err(invalid("selector must be non-empty."));
    }
    if tool == "browser_press" {
        let key = args.get("key").and_then(Value::as_str).unwrap_or_default();
        if !KEY_CHORD.is_match(key) {
            return Err(invalid("Unsupported key/chord."));
        }
    }
    Ok(())
}

/// JavaScript's `String(value)` for a JSON value.
pub(crate) fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => js::number_to_string(number.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JavaScript truthiness of a JSON value.
pub(crate) fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// An address for display with its credentials, query and fragment removed, so tokens in
/// links never reach the transcript; `invalid URL` when it cannot be read.
pub fn safe_browser_url(value: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(value) else {
        return "invalid URL".to_string();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

static CONTROL_CHARACTERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\x00-\x1f\x7f]").expect("a valid pattern"));

/// One line describing a browser call for display. The text typed by `browser_type` never
/// appears in it.
pub fn browser_description(tool: &str, args: &Object) -> String {
    let rest = js::slice(tool, 8, i64::MAX);
    let mut chars = rest.chars();
    let action = match chars.next() {
        Some(first) if !matches!(first, '\n' | '\r' | '\u{2028}' | '\u{2029}') => {
            format!("{}{}", first.to_uppercase(), chars.as_str())
        }
        _ => rest.to_string(),
    };
    let get = |key: &str| args.get(key);
    let label = if is_truthy(get("element")) {
        get("element").map(js_string).unwrap_or_default()
    } else if is_truthy(get("role")) {
        format!(
            "{} \"{}\"",
            get("role").map(js_string).unwrap_or_default(),
            get("name").map_or_else(|| "undefined".to_string(), js_string)
        )
    } else if tool != "browser_type" && is_truthy(get("text")) {
        format!("\"{}\"", get("text").map(js_string).unwrap_or_default())
    } else if is_truthy(get("selector")) {
        "selected element".to_string()
    } else {
        String::new()
    };
    let target = if is_truthy(get("url")) {
        format!(
            " {}",
            safe_browser_url(&get("url").map(js_string).unwrap_or_default())
        )
    } else if !label.is_empty() {
        format!(" {label}")
    } else if ["browser_inspect", "browser_screenshot"].contains(&tool) {
        " page".to_string()
    } else {
        String::new()
    };
    let key = if is_truthy(get("key")) {
        format!(" {}", get("key").map(js_string).unwrap_or_default())
    } else {
        String::new()
    };
    let text = format!("Browser  {action}{target}{key}");
    CONTROL_CHARACTERS
        .replace_all(js::slice(&text, 0, 240), " ")
        .into_owned()
}

#[cfg(test)]
mod tests {
    use ubume_json::json;

    use super::*;

    fn object(value: Value) -> Object {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn every_tool_accepts_a_well_formed_call() {
        let calls = json!({
            "browser_open": {},
            "browser_navigate": { "url": "http://localhost:3000" },
            "browser_inspect": {},
            "browser_click": { "element": "e7" },
            "browser_type": { "element": "e8", "text": "" },
            "browser_press": { "key": "Control+A" },
            "browser_select": { "element": "e9", "values": ["one"] },
            "browser_scroll": { "direction": "down" },
            "browser_back": {},
            "browser_forward": {},
            "browser_reload": {},
            "browser_screenshot": {},
            "browser_wait": { "text": "Ready" },
            "browser_close": {},
        });
        assert_eq!(browser_tool_names().len(), 14);
        for (tool, args) in calls.as_object().unwrap() {
            assert_eq!(
                validate_browser_arguments(tool, &object(args.clone())),
                Ok(()),
                "{tool}"
            );
        }
    }

    #[test]
    fn malformed_ambiguous_or_unbounded_calls_are_refused() {
        for (tool, args) in [
            ("browser_click", json!({})),
            ("browser_click", json!({ "role": "button" })),
            (
                "browser_click",
                json!({ "element": "e1", "selector": "button" }),
            ),
            ("browser_type", json!({ "element": "e1", "text": 4 })),
            ("browser_wait", json!({ "delayMs": 6000 })),
            (
                "browser_wait",
                json!({ "text": "Ready", "loadState": "load" }),
            ),
            ("browser_wait", json!({ "text": "Ready", "timeoutMs": 0 })),
            ("browser_select", json!({ "element": "e1", "values": [] })),
            ("browser_press", json!({ "key": "not a key" })),
            (
                "browser_scroll",
                json!({ "direction": "down", "pixels": 999_999 }),
            ),
            ("browser_close", json!({ "unexpected": true })),
        ] {
            assert!(
                validate_browser_arguments(tool, &object(args.clone())).is_err(),
                "{tool} {args}"
            );
        }
        let typed = browser_description(
            "browser_type",
            &object(json!({ "element": "e2", "text": "private-password" })),
        );
        assert!(!typed.contains("private-password"));
    }
}
