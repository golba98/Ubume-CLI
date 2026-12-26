//! The Mistral API's model inventory and the connection Mistral Vibe uses. Optional user-level
//! configuration and credential files are read without ever echoing a credential; files in
//! the workspace are never read. A model the API lists is not by itself proof that Vibe can
//! run it.

use std::time::Duration;

use indexmap::IndexMap;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::capability_profile::valid_positive_integer;
use super::failures::js_string_to_number;
use super::types::{
    DiagnosticValue, Diagnostics, InventoryFreshness, MistralExecutionClass, ModelDeployment,
    ModelRefreshState, ProviderBackendKind, ProviderModel, ProviderModelCapabilities,
    ProviderModelDiscoveryResult, ProviderModelSource, ReasoningControl, ReasoningTransport,
    RouteReadiness,
};
use super::vibe_effective_models::{isolated_python_env, read_first_line};
use crate::cancel::CancelToken;
use crate::config::layered_config::parse_toml_document;
use crate::executables::executable_resolver::{VibeResolveOptions, resolve_vibe_executable};
use crate::host::Host;
use crate::http::{HttpClient, Request, SystemHttp};
use crate::models::codex_model_capabilities::ReasoningEffortCapability;
use crate::process::command_runner::{
    CommandSpec, CommandStatus, CommandStreamHandlers, run_command,
};
use crate::process::process_validation::{FileProbe, RealFiles};
use crate::provider_launcher::local_connection::is_https_or_loopback_http_without_credentials;
use crate::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use crate::terminal::external_editor::temp_dir;

// ─── Credential files ────────────────────────────────────────────────────────────────────

/// Whitespace between a `.env` file's tokens.
fn is_env_space(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\u{0B}' | '\u{0C}' | '\r' | '\n')
}

fn is_env_key_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
}

struct EnvParser {
    source: Vec<char>,
    pos: usize,
}

impl EnvParser {
    fn at(&self, index: usize) -> Option<char> {
        self.source.get(index).copied()
    }

    fn text(&self, start: usize, end: usize) -> String {
        self.source[start..end].iter().collect()
    }

    fn skip_spaces(&mut self) {
        while self.at(self.pos).is_some_and(is_env_space) {
            self.pos += 1;
        }
    }

    fn skip_line(&mut self) {
        let mut index = self.pos;
        while self.at(index).is_some_and(|c| c != '\n' && c != '\r') {
            index += 1;
        }
        self.pos = (index + 1).min(self.source.len());
    }

    fn key(&mut self, check_export: bool) -> Option<String> {
        if check_export {
            self.skip_spaces();
        }
        let start = self.pos;
        let mut end = start;
        while self.at(end).is_some_and(is_env_key_character) {
            end += 1;
        }
        if end < self.source.len() && start < end {
            self.pos = end;
            self.skip_spaces();
            if self.pos < self.source.len() {
                if check_export
                    && end < self.pos
                    && self.text(start, end) == "export"
                    && let Some(key) = self.key(false)
                {
                    return Some(key);
                }
                match self.at(self.pos) {
                    Some('=') => {
                        self.pos += 1;
                        return Some(self.text(start, end));
                    }
                    Some(':') if self.at(self.pos + 1).is_some_and(is_env_space) => {
                        self.pos += 2;
                        return Some(self.text(start, end));
                    }
                    _ => {}
                }
            }
        }
        self.pos = start;
        None
    }

    fn quoted(&mut self, quote: char) -> Option<String> {
        let start = self.pos;
        let mut end = start + 1;
        while let Some(character) = self.at(end) {
            if character == '\\' {
                end += 2;
                continue;
            }
            if character == quote {
                let mut value = String::new();
                let mut index = start + 1;
                while index < end {
                    let character = self.source[index];
                    if character == '\\' && quote != '"' && self.at(index + 1) == Some('\r') {
                        // Outside double quotes an escaped carriage return is still a line
                        // break, normalised like any other.
                        value.push('\\');
                        index += 1;
                    } else if character == '\\' {
                        match self.at(index + 1) {
                            Some('n') if quote == '"' => value.push('\n'),
                            Some('r') if quote == '"' => value.push('\r'),
                            next => {
                                value.push('\\');
                                value.extend(next);
                            }
                        }
                        index += 2;
                    } else if character == '\r' {
                        index += 1;
                        if index >= end || self.source[index] != '\n' {
                            value.push('\n');
                        }
                    } else {
                        value.push(character);
                        index += 1;
                    }
                }
                self.pos = end + 1;
                self.skip_line();
                return Some(value);
            }
            end += 1;
        }
        None
    }

    fn value(&mut self) -> String {
        let start = self.pos;
        self.skip_spaces();
        if let Some(quote @ ('"' | '\'' | '`')) = self.at(self.pos)
            && let Some(value) = self.quoted(quote)
        {
            return value;
        }
        let mut end = start;
        while self
            .at(end)
            .is_some_and(|c| !matches!(c, '#' | '\r' | '\n'))
        {
            end += 1;
        }
        self.pos = end;
        let trim = |c: char| matches!(c, ' ' | '\t' | '\u{0B}' | '\u{0C}');
        self.text(start, end).trim_matches(trim).to_string()
    }
}

/// Reads the variables of a `.env` file as the reference runtime's `util.parseEnv` does:
/// `KEY=value` and `KEY: value` lines with an optional `export`, keys of ASCII letters,
/// digits, `_`, `.` and `-`, single, double or backtick quotes that may span lines (only
/// double quotes expand `\n` and `\r`), `#` comments, and the last value of a repeated key.
pub fn parse_env(text: &str) -> IndexMap<String, String> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut parser = EnvParser {
        source: text.chars().collect(),
        pos: 0,
    };
    let mut values = IndexMap::new();
    while parser.pos < parser.source.len() {
        match parser.key(true) {
            Some(key) => {
                let value = parser.value();
                values.insert(key, value);
            }
            None => parser.skip_line(),
        }
    }
    values
}

// ─── The connection ──────────────────────────────────────────────────────────────────────

/// Where Mistral Vibe sends requests and with which credential. Holds a secret: it is never
/// shown, logged or saved, and its debug form leaves the key out.
#[derive(Clone, PartialEq)]
pub struct MistralConnection {
    /// The API root, ending in `/v1`.
    pub base_url: String,
    /// The credential; `None` when none was found.
    pub api_key: Option<String>,
    /// Always `mistral`.
    pub provider_name: String,
    /// The environment variable Vibe reads the credential from.
    pub api_key_env: String,
    /// The `[[models]]` entries of Vibe's configuration, as written.
    pub configured_models: Vec<Value>,
}

impl std::fmt::Debug for MistralConnection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MistralConnection")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("provider_name", &self.provider_name)
            .field("api_key_env", &self.api_key_env)
            .field("configured_models", &self.configured_models)
            .finish()
    }
}

/// A file read as UTF-8 text, invalid bytes replaced; `None` when it cannot be read.
fn read_text(path: &str) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// A text value of a record field, when it is text.
fn text_field<'a>(record: &'a Object, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

/// The environment variable `name` when it is set and not empty: the reference's `||`.
fn env_nonempty<'a>(host: &'a Host, name: &str) -> Option<&'a str> {
    host.env.get(name).filter(|value| !value.is_empty())
}

/// Mistral's own API root, used when the configured address is refused.
const DEFAULT_MISTRAL_BASE_URL: &str = "https://api.mistral.ai/v1";

/// Whether `name` is an acceptable credential variable: an upper-case letter, then upper-case
/// letters, digits and `_`, ending in `_API_KEY`. Anything else could name `PYTHONPATH` or
/// another variable that changes how a program runs.
pub fn is_safe_api_key_env_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= "A_API_KEY".len()
        && bytes[0].is_ascii_uppercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
        && name.ends_with("_API_KEY")
}

/// `raw_url` as written when it is https, or http on loopback, without embedded credentials;
/// otherwise `fallback`.
fn validate_remote_https_or_loopback_url<'a>(raw_url: &'a str, fallback: &'a str) -> &'a str {
    match reqwest::Url::parse(raw_url) {
        Ok(url) if is_https_or_loopback_http_without_credentials(&url) => raw_url,
        _ => fallback,
    }
}

/// Resolves the Mistral connection Vibe would use: Vibe's user configuration
/// (`$VIBE_HOME/config.toml`) and the `.env` beside it. Files in the workspace are never read,
/// because a repository could point the credential at another server or variable. The saved
/// workspace settings win over the environment, which wins over the files. An address that is
/// not https or loopback http, or carries credentials, gives Mistral's own; a credential
/// variable that is not `NAME_API_KEY` in capitals gives `MISTRAL_API_KEY`. Credential
/// contents are never reported.
pub fn resolve_mistral_connection(
    _cwd: &str,
    config: Option<&ProviderWorkspaceOverride>,
    host: &Host,
) -> MistralConnection {
    let flavor = host.flavor();
    let home = match env_nonempty(host, "VIBE_HOME") {
        Some(home) => home.to_string(),
        None => flavor.join(&[&host.home, ".vibe"]),
    };
    let files = RealFiles;
    let document = read_text(&flavor.join(&[&home, "config.toml"]))
        .and_then(|text| parse_toml_document(&text).ok())
        .unwrap_or_default();
    let provider = match document.get("providers") {
        Some(Value::Array(items)) => items.iter().find(|item| {
            item.as_object()
                .is_some_and(|record| record.get("name").and_then(Value::as_str) == Some("mistral"))
        }),
        _ => None,
    }
    .and_then(Value::as_object);
    let raw_key_name = provider
        .and_then(|record| text_field(record, "api_key_env_var"))
        .map(js::trim)
        .unwrap_or("MISTRAL_API_KEY");
    let key_name = if is_safe_api_key_env_name(raw_key_name) {
        raw_key_name.to_string()
    } else {
        "MISTRAL_API_KEY".to_string()
    };
    let mut values: IndexMap<String, String> = IndexMap::new();
    let user_env = flavor.join(&[&home, ".env"]);
    if files.exists(&user_env)
        && let Some(text) = read_text(&user_env)
    {
        values = parse_env(&text);
    }
    let raw_base_url = config
        .and_then(|config| config.base_url.as_deref())
        .filter(|value| !value.is_empty())
        .or_else(|| env_nonempty(host, "MISTRAL_BASE_URL"))
        .or_else(|| provider.and_then(|record| text_field(record, "api_base")))
        .unwrap_or(DEFAULT_MISTRAL_BASE_URL);
    let base_url = validate_remote_https_or_loopback_url(raw_base_url, DEFAULT_MISTRAL_BASE_URL);
    let trimmed = base_url.trim_end_matches('/');
    let base_url = if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    };
    let api_key = config
        .and_then(|config| config.api_key.as_deref())
        .filter(|value| !value.is_empty())
        .or_else(|| env_nonempty(host, &key_name))
        .or_else(|| {
            values
                .get(&key_name)
                .map(String::as_str)
                .filter(|value| !value.is_empty())
        })
        .map(str::to_string);
    let configured_models = match document.get("models") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    MistralConnection {
        base_url,
        api_key,
        provider_name: "mistral".to_string(),
        api_key_env: key_name,
        configured_models,
    }
}

// ─── The API inventory ───────────────────────────────────────────────────────────────────

/// The reasoning levels Vibe offers for a Mistral reasoning model.
pub fn mistral_reasoning_levels() -> Vec<ReasoningEffortCapability> {
    vec![
        ReasoningEffortCapability {
            id: "none".to_string(),
            label: "None".to_string(),
            description: Some("Vibe Low maps to Mistral reasoning_effort=none.".to_string()),
        },
        ReasoningEffortCapability {
            id: "high".to_string(),
            label: "High".to_string(),
            description: Some("Vibe High maps to Mistral reasoning_effort=high.".to_string()),
        },
    ]
}

/// `name.replace(/[-_]/g, " ").replace(/\b\w/g, upper)`: dashes and underscores become
/// spaces and every ASCII word's first character is upper-cased.
fn model_label(name: &str) -> String {
    let mut label = String::with_capacity(name.len());
    let mut previous_word = false;
    for character in name.chars() {
        let character = if matches!(character, '-' | '_') {
            ' '
        } else {
            character
        };
        let word = character.is_ascii_alphanumeric() || character == '_';
        if word && !previous_word {
            label.push(character.to_ascii_uppercase());
        } else {
            label.push(character);
        }
        previous_word = word;
    }
    label
}

fn has_usable_id(item: &Value) -> bool {
    item.as_object()
        .and_then(|record| text_field(record, "id"))
        .is_some_and(|id| !js::trim(id).is_empty())
}

/// Turns the API's model list (`{ data: [...] }` or a bare array) into chat-capable models.
/// Archived and non-chat models are left out, a repeated id keeps its first position and its
/// last description, and labels shared by several models gain the model id. Models found
/// here are never marked as verified for Vibe.
pub fn parse_mistral_models(body: &Value) -> Result<Vec<ProviderModel>, String> {
    let items = match body {
        Value::Array(items) => items,
        Value::Object(record) => match record.get("data") {
            Some(Value::Array(items)) => items,
            _ => return Err("Malformed Mistral model inventory.".to_string()),
        },
        _ => return Err("Malformed Mistral model inventory.".to_string()),
    };
    let mut models: IndexMap<String, ProviderModel> = IndexMap::new();
    for item in items {
        let Some(record) = item.as_object() else {
            continue;
        };
        let Some(native) = text_field(record, "id") else {
            continue;
        };
        if js::trim(native).is_empty() {
            continue;
        }
        let empty = Object::new();
        let capabilities = record
            .get("capabilities")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        if capabilities.get("completion_chat") != Some(&Value::Bool(true))
            || record.get("archived") == Some(&Value::Bool(true))
        {
            continue;
        }
        let flag = |key: &str| capabilities.get(key).and_then(Value::as_bool);
        let reasoning = capabilities.get("reasoning") == Some(&Value::Bool(true));
        let levels = reasoning.then(mistral_reasoning_levels);
        let aliases: Vec<Value> = match record.get("aliases") {
            Some(Value::Array(values)) => {
                values.iter().filter(|v| v.is_string()).cloned().collect()
            }
            _ => Vec::new(),
        };
        let mut raw = record.clone();
        raw.insert("aliases".to_string(), Value::Array(aliases.clone()));
        let mut variants = vec![Value::String(native.to_string())];
        variants.extend(aliases);
        raw.insert("variantIds".to_string(), Value::Array(variants));
        let label = model_label(text_field(record, "name").unwrap_or(native));
        let context_window =
            valid_positive_integer(record.get("max_context_length")).map_or(Tri::Null, Tri::Value);
        let reasoning_control = match &levels {
            Some(levels) => ReasoningControl::Levels {
                levels: levels.clone(),
                // Nothing is sent without a pick, and what Vibe then does is its own.
                r#default: String::new(),
                transport: ReasoningTransport::Parameter,
            },
            None if capabilities.get("reasoning") == Some(&Value::Bool(false)) => {
                ReasoningControl::Unsupported
            }
            None => ReasoningControl::Unknown,
        };
        models.insert(
            native.to_string(),
            ProviderModel {
                mistral_execution_class: Some(MistralExecutionClass::CustomVibe),
                execution_verified: Some(false),
                provider_id: Some(ProviderId::Mistral),
                deployment: Some(ModelDeployment::Remote),
                verified_at: None,
                available: Tri::Value(true),
                capabilities: Some(ProviderModelCapabilities {
                    chat: Some(true),
                    tools: flag("function_calling"),
                    vision: flag("vision"),
                    reasoning: flag("reasoning"),
                }),
                context_window,
                reasoning_control: Some(reasoning_control),
                id: native.to_string(),
                model_id: native.to_string(),
                label,
                description: None,
                default_reasoning_level: None,
                supported_reasoning_levels: levels,
                source: Some(ProviderModelSource::Discovered),
                canonical_id: None,
                family: None,
                version: None,
                is_fallback: None,
                discovery_kind: None,
                effort_source: None,
                effort_verified: None,
                raw: Tri::Value(Value::Object(raw)),
            },
        );
    }
    if !items.is_empty() && !items.iter().any(has_usable_id) {
        return Err("Malformed Mistral model entries.".to_string());
    }
    let mut counts: IndexMap<String, usize> = IndexMap::new();
    for model in models.values() {
        *counts.entry(model.label.clone()).or_default() += 1;
    }
    Ok(models
        .into_values()
        .map(|mut model| {
            if counts.get(&model.label).copied().unwrap_or(0) > 1 {
                model.label = format!("{} ({})", model.label, model.model_id);
            }
            model
        })
        .collect())
}

/// What [`fetch_mistral_models`] asks for.
#[derive(Default)]
pub struct FetchMistralModelsOptions<'a> {
    /// The workspace folder whose Vibe configuration applies.
    pub cwd: &'a str,
    /// The workspace's saved Mistral settings: an endpoint and a key that win over the rest.
    pub provider_config: Option<&'a ProviderWorkspaceOverride>,
    /// Stops the request when cancelled. Without it the request is limited to 15 seconds.
    pub signal: Option<&'a CancelToken>,
    /// The client that sends the request. Without one the system client is used, and when no
    /// key is configured Vibe's own key lookup is asked first.
    pub http: Option<&'a dyn HttpClient>,
}

/// The Python program that asks Vibe's installed key lookup for the credential named by its
/// first argument and prints it.
const KEY_LOOKUP: &str = "import sys; from vibe.utils.api_keys import resolve_api_key; sys.stdout.write(resolve_api_key(sys.argv[1]) or '')";

/// The interpreter of a `#!/path` line with no whitespace in the path.
fn strict_interpreter(first_line: &str) -> Option<&str> {
    let body = first_line.strip_prefix("#!")?;
    let valid = body.starts_with('/') && body.len() > 1 && !body.chars().any(js::is_whitespace);
    valid.then_some(body)
}

/// Asks the installed Vibe for its stored credential, as Vibe itself would find it.
fn keyring_api_key(
    options: &FetchMistralModelsOptions<'_>,
    key_env: &str,
    host: &Host,
) -> Option<Option<String>> {
    let resolve = VibeResolveOptions {
        cwd: Some(options.cwd),
        ..VibeResolveOptions::default()
    };
    let executable = resolve_vibe_executable(resolve, host, &RealFiles).ok()?;
    // A bare name found through the search path is not read: only a located file is.
    let first_line = match executable {
        Some(executable) if host.flavor().is_absolute(&executable) => {
            read_first_line(&executable).ok()?
        }
        _ => String::new(),
    };
    let interpreter = strict_interpreter(&first_line)?;
    let spec = CommandSpec {
        executable: interpreter.to_string(),
        args: vec![
            "-I".to_string(),
            "-c".to_string(),
            KEY_LOOKUP.to_string(),
            key_env.to_string(),
        ],
        // A neutral folder and an isolated interpreter: the workspace is untrusted.
        cwd: temp_dir(host),
        env: Some(isolated_python_env(host)),
        timeout_ms: Some(3000.0),
        signal: options.signal.cloned(),
        ..CommandSpec::default()
    };
    let result = run_command(spec, CommandStreamHandlers::default(), host)
        .ok()?
        .wait();
    (result.exit_code == Some(0) && result.status == CommandStatus::Completed).then(|| {
        let key = js::trim(&result.stdout);
        (!key.is_empty()).then(|| key.to_string())
    })
}

fn discovery(
    status: RouteReadiness,
    models: Vec<ProviderModel>,
    freshness: InventoryFreshness,
) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        complete: None,
        status,
        provider_id: ProviderId::Mistral,
        backend_kind: ProviderBackendKind::MistralVibeCliAuth,
        models,
        message: None,
        diagnostics: None,
        local_backend: None,
        freshness: Some(freshness),
        refresh_state: None,
        verified_at: None,
    }
}

fn failed(state: ModelRefreshState, message: &str) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        refresh_state: Some(state),
        message: Some(message.to_string()),
        ..discovery(
            RouteReadiness::NotConfigured,
            Vec::new(),
            InventoryFreshness::Unverified,
        )
    }
}

/// Fetches the API's model list with the credential Vibe would use. Missing credentials,
/// HTTP failures, network failures and malformed lists all give unverified results whose
/// messages carry no server text and no credential.
pub fn fetch_mistral_models(
    options: &FetchMistralModelsOptions<'_>,
    host: &Host,
) -> ProviderModelDiscoveryResult {
    let mut connection = resolve_mistral_connection(options.cwd, options.provider_config, host);
    if connection.api_key.is_none()
        && options.http.is_none()
        && let Some(key) = keyring_api_key(options, &connection.api_key_env, host)
    {
        connection.api_key = key;
    }
    let Some(api_key) = connection.api_key.clone() else {
        return failed(
            ModelRefreshState::AuthRequired,
            "Mistral API credentials are required for live model discovery; Vibe authentication is unchanged.",
        );
    };
    let mut request = Request::get(&format!("{}/models", connection.base_url))
        .header("Authorization", &format!("Bearer {api_key}"))
        .manual_redirect();
    let own_signal = CancelToken::new();
    let signal = match options.signal {
        Some(signal) => signal,
        None => {
            request = request.timeout(Duration::from_millis(15_000));
            &own_signal
        }
    };
    let response = match options.http {
        Some(http) => http.send(request, signal),
        None => SystemHttp.send(request, signal),
    };
    let unreachable = || {
        failed(
            ModelRefreshState::Failed,
            "Mistral model discovery failed or timed out; check credentials and endpoint.",
        )
    };
    let Ok(response) = response else {
        return unreachable();
    };
    if !response.ok() {
        let status = response.status;
        let retry = js_string_to_number(response.header("retry-after").as_deref().unwrap_or(""));
        let retry = if retry.is_nan() || retry == 0.0 {
            5.0
        } else {
            retry
        };
        let mut diagnostics = Diagnostics::new();
        diagnostics.insert(
            "httpStatus".to_string(),
            DiagnosticValue::Number(f64::from(status)),
        );
        diagnostics.insert(
            "retryAfterMs".to_string(),
            DiagnosticValue::Number((retry.max(0.0) * 1000.0).min(300_000.0)),
        );
        let state = if status == 401 || status == 403 {
            ModelRefreshState::AuthRequired
        } else {
            ModelRefreshState::Failed
        };
        return ProviderModelDiscoveryResult {
            diagnostics: Some(diagnostics),
            ..failed(
                state,
                &format!("Mistral model discovery failed (HTTP {status})."),
            )
        };
    }
    let Ok(body) = response.json() else {
        return unreachable();
    };
    let Ok(models) = parse_mistral_models(&body) else {
        return unreachable();
    };
    let models = models
        .into_iter()
        .map(|mut model| {
            let aliases: Vec<Value> = connection
                .configured_models
                .iter()
                .filter_map(Value::as_object)
                .filter(|item| {
                    text_field(item, "provider") == Some("mistral")
                        && text_field(item, "name") == Some(model.model_id.as_str())
                })
                .filter_map(|item| item.get("alias").filter(|alias| alias.is_string()))
                .cloned()
                .collect();
            let mut raw = match &model.raw {
                Tri::Value(Value::Object(raw)) => raw.clone(),
                _ => Object::new(),
            };
            raw.insert("vibeAliases".to_string(), Value::Array(aliases));
            model.raw = Tri::Value(Value::Object(raw));
            model
        })
        .collect();
    discovery(RouteReadiness::Ready, models, InventoryFreshness::Verified)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_files_follow_the_runtime_reader() {
        let parsed = parse_env("export A = 'x y' # c\nB=\"a\\nb\"\nC: v\n bad key=1\nA=2");
        assert_eq!(parsed.get("A").map(String::as_str), Some("2"));
        assert_eq!(parsed.get("B").map(String::as_str), Some("a\nb"));
        assert_eq!(parsed.get("C").map(String::as_str), Some("v"));
        assert_eq!(parsed.len(), 3);
    }

    #[test]
    fn labels_capitalize_ascii_words() {
        assert_eq!(model_label("mistral-large_4"), "Mistral Large 4");
        assert_eq!(model_label("éa-b"), "éA B");
    }

    #[test]
    fn the_debug_form_hides_the_key() {
        let connection = MistralConnection {
            base_url: "https://x/v1".into(),
            api_key: Some("sk-secret".into()),
            provider_name: "mistral".into(),
            api_key_env: "MISTRAL_API_KEY".into(),
            configured_models: Vec::new(),
        };
        assert!(!format!("{connection:?}").contains("sk-secret"));
    }
}
