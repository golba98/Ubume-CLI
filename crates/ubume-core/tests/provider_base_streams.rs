//! Replays the provider stream and approval helpers against the reference
//! (`parity/core/provider_base_streams.ts`): JSON-lines framing over chopped input, canonical
//! JSON, workspace paths, approval actions and selection, native session continuation, and
//! the local server connection with its identity under a zero salt.

use std::cell::RefCell;

use serde::Deserialize;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::external_sessions::types::ExternalSessionSource;
use ubume_core::host::Host;
use ubume_core::provider_launcher::local_connection::{
    canonical_local_url, local_connection_identity_salted, resolve_local_connection,
};
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::json_lines::{DEFAULT_MAX_RECORD_CHARS, JsonLines};
use ubume_core::provider_runtime::native_continuation::{
    completed_native_session, native_continuation,
};
use ubume_core::provider_runtime::provider_approval_queue::{
    canonical_json, display_workspace_path, is_outside_workspace,
};
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_core::providers::tool_approval::{selected_tool_approval_action, tool_approval_actions};
use ubume_core::providers::types::{ToolApprovalAction, ToolApprovalRequest, ToolApprovalResult};
use ubume_core::workspace::conversation_store::NativeSessionReference;
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

/// Every number as a double, so JSON integers and doubles compare by value.
fn numbers_as_doubles(value: &Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(numbers_as_doubles).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| (key.clone(), numbers_as_doubles(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[derive(Deserialize)]
struct StreamCase {
    chunks: Vec<String>,
    max: Option<usize>,
    flush: bool,
    events: Vec<(String, Value)>,
    errors: Vec<Option<String>>,
    error: Option<String>,
    records: u64,
}

#[derive(Deserialize)]
struct CanonicalCase {
    input: Value,
    text: String,
}

#[derive(Deserialize)]
struct PathCase {
    workspace: String,
    path: String,
    display: String,
    outside: bool,
}

#[derive(Deserialize)]
struct Selection {
    result: ToolApprovalResult,
    action: Option<ToolApprovalAction>,
}

#[derive(Deserialize)]
struct ApprovalCase {
    request: ToolApprovalRequest,
    actions: Vec<ToolApprovalAction>,
    selections: Vec<Selection>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContinuationCase {
    request: Value,
    source: ExternalSessionSource,
    found: Option<NativeSessionReference>,
    session_id: String,
    response: String,
    completed: NativeSessionReference,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resolved {
    settings: ProviderWorkspaceOverride,
    base_url: String,
    api_key: String,
    local_backend: LocalBackendId,
}

#[derive(Deserialize)]
struct ConnectionCase {
    local: Option<ProviderWorkspaceOverride>,
    backend: LocalBackendId,
    env: Vec<(String, String)>,
    cache: Option<String>,
    resolved: Resolved,
    identity: String,
}

#[derive(Deserialize)]
struct UrlCase {
    url: String,
    canonical: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    streams: Vec<StreamCase>,
    canonical: Vec<CanonicalCase>,
    paths: Vec<PathCase>,
    approvals: Vec<ApprovalCase>,
    continuations: Vec<ContinuationCase>,
    canonical_urls: Vec<UrlCase>,
}

/// The environment objects of the golden, kept in their written order.
fn env_pairs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(String, String)>, D::Error> {
    let record = ubume_json::Object::deserialize(deserializer)?;
    Ok(record
        .into_iter()
        .map(|(name, value)| (name, value.as_str().unwrap_or_default().to_string()))
        .collect())
}

#[derive(Deserialize)]
struct ConnectionCaseRaw {
    local: Option<ProviderWorkspaceOverride>,
    backend: LocalBackendId,
    #[serde(deserialize_with = "env_pairs")]
    env: Vec<(String, String)>,
    cache: Option<String>,
    resolved: Resolved,
    identity: String,
}

impl From<ConnectionCaseRaw> for ConnectionCase {
    fn from(raw: ConnectionCaseRaw) -> ConnectionCase {
        ConnectionCase {
            local: raw.local,
            backend: raw.backend,
            env: raw.env,
            cache: raw.cache,
            resolved: raw.resolved,
            identity: raw.identity,
        }
    }
}

#[test]
fn stream_and_approval_helpers_match_the_reference() {
    let mut golden: Value = load_golden("core", "provider_base_streams.json");
    let connections: Vec<ConnectionCase> =
        serde_json::from_value::<Vec<ConnectionCaseRaw>>(golden["connections"].take())
            .unwrap()
            .into_iter()
            .map(ConnectionCase::from)
            .collect();
    let golden: Golden = serde_json::from_value(golden).unwrap();
    let mut report = Report::default();

    for (index, case) in golden.streams.iter().enumerate() {
        let events = RefCell::new(Vec::<(String, Value)>::new());
        let mut errors = Vec::new();
        let (error, records) = {
            let mut reader = JsonLines::with_diagnostics(
                |record| {
                    events
                        .borrow_mut()
                        .push(("record".into(), numbers_as_doubles(&Value::Object(record))))
                },
                |line: &str| {
                    events
                        .borrow_mut()
                        .push(("diagnostic".into(), Value::String(line.into())))
                },
                case.max.unwrap_or(DEFAULT_MAX_RECORD_CHARS),
            );
            for chunk in &case.chunks {
                reader.push(chunk);
                errors.push(reader.error().map(str::to_string));
            }
            if case.flush {
                reader.flush();
            }
            (reader.error().map(str::to_string), reader.records())
        };
        let want: Vec<(String, Value)> = case
            .events
            .iter()
            .map(|(kind, value)| (kind.clone(), numbers_as_doubles(value)))
            .collect();
        report.check(
            || format!("stream {index} events {:?}", case.chunks),
            events.into_inner(),
            want,
        );
        report.check(
            || format!("stream {index} errors"),
            errors,
            case.errors.clone(),
        );
        report.check(
            || format!("stream {index} error"),
            error,
            case.error.clone(),
        );
        report.check(|| format!("stream {index} records"), records, case.records);
    }

    for case in &golden.canonical {
        report.check(
            || format!("canonical {:?}", case.input),
            canonical_json(&case.input),
            case.text.clone(),
        );
    }

    let posix = Host::new(Platform::Linux, Env::new(Platform::Linux), "/", "/");
    for case in &golden.paths {
        report.check(
            || format!("display {:?} in {:?}", case.path, case.workspace),
            display_workspace_path(&case.path, &case.workspace, &posix),
            case.display.clone(),
        );
        report.check(
            || format!("outside {:?} in {:?}", case.path, case.workspace),
            is_outside_workspace(&case.path, &case.workspace, &posix),
            case.outside,
        );
    }

    for (index, case) in golden.approvals.iter().enumerate() {
        report.check(
            || format!("approval {index} actions {:?}", case.request),
            tool_approval_actions(&case.request),
            case.actions.clone(),
        );
        for selection in &case.selections {
            report.check(
                || format!("approval {index} selection {:?}", selection.result),
                selected_tool_approval_action(&case.request, &selection.result),
                selection.action.clone(),
            );
        }
    }

    let runtime = ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::Linux,
    ))
    .unwrap();
    for (index, case) in golden.continuations.iter().enumerate() {
        let mut request = case.request.clone();
        request["runtime"] = runtime.clone();
        request["workspaceRoot"] = Value::String("/workspace".into());
        let request: ProviderChatRequest = serde_json::from_value(request).unwrap();
        report.check(
            || format!("continuation {index} {:?} {:?}", case.source, case.request),
            native_continuation(&request, case.source),
            case.found.clone(),
        );
        report.check(
            || format!("completed {index}"),
            completed_native_session(&request, case.source, &case.session_id, &case.response),
            case.completed.clone(),
        );
    }

    let home = tempfile::tempdir().unwrap();
    let home_path = home.path().to_string_lossy().into_owned();
    let auth = home.path().join(".unsloth/studio/auth");
    std::fs::create_dir_all(&auth).unwrap();
    let cache_path = auth.join("agent_api_key.json");
    for (index, case) in connections.iter().enumerate() {
        match &case.cache {
            Some(text) => std::fs::write(&cache_path, text).unwrap(),
            None => {
                let _ = std::fs::remove_file(&cache_path);
            }
        }
        let mut env = Env::from_pairs(Platform::current(), case.env.iter().cloned());
        env.set("HOME", &home_path);
        env.remove("USERPROFILE");
        let host = Host::new(Platform::current(), env, &home_path, &home_path);
        let resolved = resolve_local_connection(case.local.as_ref(), case.backend, &host);
        let what = |part: &str| {
            format!(
                "connection {index} {part}: {:?} {:?} env={:?} cache={:?}",
                case.local, case.backend, case.env, case.cache
            )
        };
        report.check(
            || what("settings"),
            &resolved.settings,
            &case.resolved.settings,
        );
        report.check(
            || what("base URL"),
            &resolved.base_url,
            &case.resolved.base_url,
        );
        report.check(
            || what("API key"),
            &resolved.api_key,
            &case.resolved.api_key,
        );
        report.check(
            || what("backend"),
            resolved.local_backend,
            case.resolved.local_backend,
        );
        report.check(
            || what("identity"),
            local_connection_identity_salted(&[0; 32], case.local.as_ref(), case.backend, &host),
            case.identity.clone(),
        );
    }
    for case in &golden.canonical_urls {
        report.check(
            || format!("canonical URL {:?}", case.url),
            canonical_local_url(&case.url),
            case.canonical.clone(),
        );
    }
    report.finish("provider_base_streams");
}
