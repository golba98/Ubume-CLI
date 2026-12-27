//! What the model picker shows: `golden/cli/app_models_picker.json`, made by the reference's
//! own hook, replayed against the port over many combinations of pending provider, active
//! route, saved settings, OpenAI capabilities, provider errors, rejected models and Local
//! server transactions.

mod app_support;

use std::collections::HashMap;

use app_support::{app, prepared};
use serde::Deserialize;
use ubume_cli::app::models::use_model_picker_model::model_picker;
use ubume_cli::runtime::event_loop::Application;
use ubume_core::config::runtime_types::PartialRuntimeConfig;
use ubume_core::models::codex_model_capabilities::CodexModelCapabilities;
use ubume_core::models::model_catalog::provider_connection_key;
use ubume_core::models::selection_coordinator::{LocalSelectionChanges, LocalSelectionPhase};
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_runtime::failures::{ProviderFailure, ProviderFailureKind};
use ubume_core::provider_runtime::types::ProviderModelDiscoveryResult;
use ubume_json::{Value, to_value};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Rejected {
    #[serde(rename = "providerId")]
    provider_id: ProviderId,
    model: String,
}

#[derive(Deserialize)]
struct Local {
    backend: LocalBackendId,
    config: ProviderWorkspaceOverride,
    phase: String,
    message: Option<String>,
    discovery: Option<ProviderModelDiscoveryResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    pending: Option<ProviderId>,
    config: ProviderWorkspaceConfig,
    model: String,
    capabilities: Option<CodexModelCapabilities>,
    errors: HashMap<ProviderId, String>,
    rejected: Vec<Rejected>,
    local: Option<Local>,
}

#[derive(Deserialize)]
struct Case {
    input: Input,
    output: Value,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

/// `value` without the keys that hold `null`, which the reference leaves out.
fn without_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key, without_nulls(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(without_nulls).collect()),
        other => other,
    }
}

#[test]
fn the_picker_shows_what_the_reference_hook_shows() {
    let golden: Golden = load_golden("cli", "app_models_picker.json");
    let mut report = Report::default();
    for (number, case) in golden.cases.iter().enumerate() {
        let input = &case.input;
        let (_sandbox, host) = prepared();
        let mut app = app(&host, &[]);
        let route = input.config.active_route.clone().expect("an active route");
        app.state
            .provider_workspace_config
            .set(input.config.clone());
        // The case's `reasoningLevel` is left out. It changes nothing the reference shows here,
        // but in Ubume a configured level is what Default means for Codex
        // (`default_is_named_after_the_level_in_codexs_own_configuration`).
        app.state
            .session_runtime_override
            .set(PartialRuntimeConfig {
                model: Some(input.model.clone()),
                ..PartialRuntimeConfig::default()
            });
        app.state.pending_route_provider_id.set(input.pending);
        app.state.model_capabilities.set(input.capabilities.clone());
        app.state.provider_model_errors.set(input.errors.clone());
        app.commit();
        assert_eq!(app.derived.active_route.provider_id, route.provider_id);
        assert_eq!(app.derived.active_route.model_id, route.model_id);
        assert_eq!(app.derived.active_route.local_backend, route.local_backend);

        let connection_of = |provider: ProviderId| {
            provider_connection_key(
                &host,
                provider,
                &app.services.workspace_root,
                &input.config,
                (route.provider_id == provider)
                    .then_some(route.local_backend)
                    .flatten(),
            )
        };
        let mut rejections: Vec<(String, &str)> = Vec::new();
        for rejected in &input.rejected {
            rejections.push((connection_of(rejected.provider_id), &rejected.model));
            if rejected.provider_id == ProviderId::Local && input.local.is_some() {
                rejections.push(("candidate-connection".to_string(), &rejected.model));
            }
        }
        if let Some(local) = &input.local {
            let coordinator = &mut app.state.selection_coordinator;
            let transition =
                coordinator.begin_local(local.backend, "candidate-connection", &local.config);
            coordinator.update_local(
                &transition,
                LocalSelectionChanges {
                    phase: Some(match local.phase.as_str() {
                        "checking" => LocalSelectionPhase::Checking,
                        "picking" => LocalSelectionPhase::Picking,
                        "failed" => LocalSelectionPhase::Failed,
                        _ => LocalSelectionPhase::Validating,
                    }),
                    message: local.message.clone().map(Some),
                    discovery: local.discovery.clone().map(Some),
                    ..LocalSelectionChanges::default()
                },
            );
        }
        for (connection, model) in &rejections {
            app.state.selection_coordinator.reject(
                connection,
                model,
                ProviderFailure {
                    kind: ProviderFailureKind::ModelUnavailable,
                    message: "gone".to_string(),
                    retryable: false,
                    retry_after_ms: None,
                    elapsed_ms: None,
                    timeout_phase: None,
                },
                None,
            );
        }
        app.commit();

        let picker = model_picker(&app);
        let got = ubume_json::json!({
            "modelPickerProviderId": picker.provider_id,
            "modelPickerModels": picker.models,
            "modelPickerCurrentModel": picker.current_model,
            "modelPickerProviderLabel": picker.provider_label,
            "modelPickerEmptyMessage": picker.empty_message,
        });
        let _ = to_value(&picker.provider_id);
        for field in [
            "modelPickerProviderId",
            "modelPickerModels",
            "modelPickerCurrentModel",
            "modelPickerProviderLabel",
            "modelPickerEmptyMessage",
        ] {
            // Not recorded for Codex where it depends on the model in use, which Ubume looks
            // for in the list it shows. The other two fields are always there.
            if matches!(field, "modelPickerCurrentModel" | "modelPickerEmptyMessage")
                && case.output.get(field).is_none()
            {
                continue;
            }
            report.check(
                || format!("case {number}: {field}"),
                without_nulls(got[field].clone()),
                without_nulls(case.output[field].clone()),
            );
        }
    }
    report.finish("app_models_picker");
}
