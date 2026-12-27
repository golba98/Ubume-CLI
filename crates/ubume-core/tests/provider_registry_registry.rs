//! Replays `parity/core/provider_registry_registry.ts`: the picker's provider records for a set
//! of workspace configurations on both channels, the provider order and default, the manual
//! install and setup commands, the runtime labels and the effective runtime of a route.

use std::sync::Arc;

use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::Value as Json;
use ubume_core::clock::SystemClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::http::SystemHttp;
use ubume_core::provider_launcher::registry::{
    BuildProviderRegistryOptions, build_provider_registry, get_default_provider_id,
    get_provider_order, is_known_provider_id,
};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_launcher::workspace_config::parse_provider_workspace_config;
use ubume_core::provider_runtime::registry::{
    ProviderRegistry, effective_provider_runtime, format_runtime_provider_label,
    get_provider_setup_plan, is_provider_routable_in_ubume,
};
use ubume_core::provider_runtime::types::{
    DiagnosticValue, Diagnostics, ProviderBackendKind, ProviderRoute,
};
use ubume_core::{Env, Host, Platform};
use ubume_json::parse_slice;
use ubume_testkit::{IsolatedEnv, Report, load_golden};

#[derive(Deserialize)]
struct Case {
    raw: Json,
    order: Vec<String>,
    #[serde(rename = "defaultProvider")]
    default_provider: String,
    records: Vec<Json>,
}

#[derive(Deserialize)]
struct Pure {
    known: Vec<(String, bool)>,
    labels: Vec<(String, String)>,
    plans: Vec<(String, bool, Json)>,
    routable: Vec<Vec<(String, String, bool)>>,
    effective: Vec<(String, Json, Option<String>, Json)>,
}

#[derive(Deserialize)]
struct Golden {
    published: Vec<Case>,
    dev: Vec<Case>,
    pure: Pure,
}

/// A record as the reference writes it: absent and `null` are the same, and the isolated
/// root is a placeholder.
fn dropped_nulls(value: &Json, root: &str) -> Json {
    match value {
        Json::Object(map) => Json::Object(
            map.iter()
                .filter(|(_, item)| !item.is_null())
                .map(|(key, item)| (key.clone(), dropped_nulls(item, root)))
                .collect(),
        ),
        Json::Array(items) => {
            Json::Array(items.iter().map(|item| dropped_nulls(item, root)).collect())
        }
        Json::String(text) => Json::String(text.replace(root, "<ROOT>")),
        other => other.clone(),
    }
}

fn host(sandbox: &IsolatedEnv, channel: Option<&str>) -> Host {
    let root = sandbox.root().display().to_string();
    let home = format!("{root}/home");
    let missing = format!("{root}/missing-executable");
    let mut pairs: Vec<(String, String)> = vec![
        ("PATH".into(), String::new()),
        ("HOME".into(), home.clone()),
        ("USERPROFILE".into(), home.clone()),
        ("CODEX_HOME".into(), format!("{root}/codex")),
        ("UBUME_DATA_DIR".into(), format!("{root}/data")),
        ("UBUME_PLAN_DIR".into(), format!("{root}/plans")),
        ("CLAUDE_CONFIG_DIR".into(), format!("{root}/claude")),
        ("VIBE_HOME".into(), format!("{root}/vibe")),
        ("XDG_DATA_HOME".into(), format!("{root}/xdg")),
        ("XDG_CONFIG_HOME".into(), format!("{root}/xdg")),
        ("CODEX_EXECUTABLE".into(), missing.clone()),
        ("CLAUDE_EXECUTABLE".into(), missing),
        ("UBUME_UPDATE_CHECK".into(), "0".into()),
    ];
    if let Some(channel) = channel {
        pairs.push(("UBUME_CHANNEL".into(), channel.into()));
    }
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), pairs),
        &home,
        &format!("{root}/project"),
    )
}

fn registry_for(host: &Host) -> ProviderRegistry {
    ProviderRegistry::new(host.clone(), Arc::new(SystemHttp), Arc::new(SystemClock))
}

fn diagnostics(pairs: &[(&str, &str, &str)]) -> IndexMap<String, Diagnostics> {
    let mut out: IndexMap<String, Diagnostics> = IndexMap::new();
    for (provider, key, value) in pairs {
        out.entry((*provider).to_string()).or_default().insert(
            (*key).to_string(),
            DiagnosticValue::Text((*value).to_string()),
        );
    }
    out
}

fn id(text: &str) -> ProviderId {
    ProviderId::from_id(text).unwrap_or_else(|| panic!("{text} is a provider id"))
}

fn replay_records(label: &str, cases: &[Case], channel: Option<&str>, report: &mut Report) {
    let sandbox = IsolatedEnv::new();
    let root = sandbox.root().display().to_string();
    let host = host(&sandbox, channel);
    let registry = registry_for(&host);
    for case in cases {
        let config = parse_provider_workspace_config(
            &parse_slice(case.raw.to_string().as_bytes()).expect("the configuration parses"),
            &host.env,
        );
        let config = (!case.raw.is_null()).then_some(config);
        report.check(
            || format!("{label} order"),
            get_provider_order(&host.env)
                .iter()
                .map(|provider| provider.id().to_string())
                .collect::<Vec<_>>(),
            case.order.clone(),
        );
        report.check(
            || format!("{label} default of {}", case.raw),
            get_default_provider_id(config.as_ref(), &host.env)
                .id()
                .to_string(),
            case.default_provider.clone(),
        );
        let variants = [
            ("gpt-5.4", IndexMap::new(), IndexMap::new()),
            (
                "gpt-5.5",
                diagnostics(&[("mistral", "availabilityStatus", "checking")]),
                [("anthropic".to_string(), "setup failed".to_string())]
                    .into_iter()
                    .collect(),
            ),
            (
                "gpt-5.5",
                diagnostics(&[("mistral", "availabilityStatus", "unavailable")]),
                IndexMap::new(),
            ),
        ];
        for (number, (model, diagnostics, errors)) in variants.iter().enumerate() {
            let records = build_provider_registry(
                &registry,
                &BuildProviderRegistryOptions {
                    active_model: model,
                    workspace_config: config.as_ref(),
                    diagnostics: Some(diagnostics),
                    route_errors: Some(errors),
                    env: None,
                },
            );
            let got = serde_json::to_value(&records).expect("records serialize");
            report.check(
                || format!("{label} records #{number} of {}", case.raw),
                dropped_nulls(&got, &root),
                dropped_nulls(
                    &Json::Array(case.records[number].as_array().cloned().unwrap_or_default()),
                    &root,
                ),
            );
        }
    }
}

#[test]
fn provider_records_match_the_reference() {
    let golden: Golden = load_golden("core", "provider_registry_registry.json");
    let mut report = Report::default();
    replay_records("published", &golden.published, None, &mut report);
    replay_records("dev", &golden.dev, Some("local-dev"), &mut report);
    report.finish("provider_registry_registry records");
}

#[test]
fn pure_helpers_match_the_reference() {
    let golden: Golden = load_golden("core", "provider_registry_registry.json");
    let pure = golden.pure;
    let mut report = Report::default();
    for (name, known) in &pure.known {
        report.check(
            || format!("known {name}"),
            is_known_provider_id(name),
            *known,
        );
    }
    for (name, label) in &pure.labels {
        report.check(
            || format!("label {name}"),
            format_runtime_provider_label(id(name)).to_string(),
            label.clone(),
        );
    }
    for (name, windows, plan) in &pure.plans {
        let Some(provider) = ProviderId::from_id(name) else {
            // `antigravity` is not a provider id here; the reference answers with an empty plan.
            report.check(
                || format!("plan {name}"),
                serde_json::json!({ "installCommand": null, "setupCommand": "" }),
                plan.clone(),
            );
            continue;
        };
        let got = get_provider_setup_plan(provider, *windows);
        let value = serde_json::json!({
            "installCommand": got.install_command,
            "setupCommand": got.setup_command,
        });
        report.check(
            || format!("plan {name} windows={windows}"),
            value,
            plan.clone(),
        );
    }
    for group in &pure.routable {
        for (channel, name, routable) in group {
            let sandbox = IsolatedEnv::new();
            let host = host(&sandbox, (channel == "local-dev").then_some("local-dev"));
            report.check(
                || format!("routable {name} on {channel}"),
                is_provider_routable_in_ubume(id(name), &host.env),
                *routable,
            );
        }
    }
    let resolved = resolve_runtime_config(&default_runtime_config(), Platform::current());
    for (name, config, reasoning, want) in &pure.effective {
        let provider = parse_provider_workspace_config(
            &parse_slice(config.to_string().as_bytes()).expect("the configuration parses"),
            &Env::from_pairs(Platform::current(), [("UBUME_CHANNEL", "local-dev")]),
        );
        let mut runtime = resolved.clone();
        runtime.model = "gpt-5.4".into();
        runtime.reasoning_level = "medium".into();
        runtime.antigravity_command_path = None;
        runtime.codex_command_path = None;
        let got = effective_provider_runtime(
            &runtime,
            &provider,
            &ProviderRoute {
                provider_id: id(name),
                model_id: "m".into(),
                backend_kind: ProviderBackendKind::CodexCliAuth,
                reasoning: reasoning.clone(),
                local_backend: None,
            },
        );
        let pick = |key: &str| want.get(key).and_then(Json::as_str).map(str::to_string);
        report.check(
            || format!("effective {name} model"),
            got.model.clone(),
            pick("model").unwrap_or_default(),
        );
        // Where nothing is recorded, no level is right.
        report.check(
            || format!("effective {name} reasoning {config}"),
            got.reasoning_level.clone(),
            pick("reasoningLevel").unwrap_or_default(),
        );
        report.check(
            || format!("effective {name} agy path {config}"),
            got.antigravity_command_path.clone(),
            pick("antigravityCommandPath"),
        );
        report.check(
            || format!("effective {name} codex path {config}"),
            got.codex_command_path.clone(),
            pick("codexCommandPath"),
        );
    }
    report.finish("provider_registry_registry pure");
}
