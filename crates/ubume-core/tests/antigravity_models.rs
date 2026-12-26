//! Replays `golden/core/antigravity_models.json` (`parity/core/antigravity_models.ts`): `agy
//! models` output parsed into models, selector lookups, display labels, legacy ids, the
//! `/effort` probe's metadata and the permission mode of a request.

use serde::Deserialize;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::settings::Mode;
use ubume_core::env::Platform;
use ubume_core::provider_runtime::antigravity::{
    ANTIGRAVITY_DEFAULT_MODEL_ID, ANTIGRAVITY_DEFAULT_REASONING, GOOGLE_DEFAULT_MODEL_ID,
    agy_effort_metadata, agy_permission_mode, antigravity_model_label, apply_agy_effort_metadata,
    get_agy_model_selector, migrate_antigravity_legacy_model_id, parse_agy_models_output,
};
use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderChatRequest, ProviderId, ProviderModel, ProviderRoute, RunIntent,
};
use ubume_json::{Tri, Value};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    constants: Constants,
    parses: Vec<ParseCase>,
    #[serde(rename = "catalogQueries")]
    catalog_queries: Vec<CatalogCase>,
    migrations: Vec<Migration>,
    #[serde(rename = "labelCases")]
    label_cases: Vec<LabelCase>,
    efforts: Vec<EffortCase>,
    permissions: Vec<PermissionCase>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Constants {
    default_model_id: String,
    default_reasoning: String,
    google_default_model_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DescribedModel {
    model: Value,
    raw_text: Option<String>,
}

#[derive(Deserialize)]
struct ParseCase {
    stdout: String,
    models: Vec<DescribedModel>,
    selectors: Vec<(String, Option<String>, Option<String>)>,
}

#[derive(Deserialize)]
struct CatalogCase {
    models: Vec<ProviderModel>,
    queries: Vec<(String, Option<String>, Option<String>)>,
}

#[derive(Deserialize)]
struct Migration {
    id: String,
    result: Value,
}

#[derive(Deserialize)]
struct LabelCase {
    active: Vec<ProviderModel>,
    labels: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EffortCase {
    model: ProviderModel,
    output: String,
    same: bool,
    result: Value,
    raw_text: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionCase {
    run_intent: Option<String>,
    mode: String,
    result: String,
}

fn json<T: serde::Serialize>(value: &T) -> Value {
    ubume_json::to_value(value).unwrap()
}

/// `JSON.stringify(model.raw)`: `None` when the field is absent.
fn raw_text(model: &ProviderModel) -> Option<String> {
    match &model.raw {
        Tri::Absent => None,
        Tri::Null => Some("null".to_string()),
        Tri::Value(raw) => Some(ubume_json::stringify(raw)),
    }
}

#[test]
fn agy_model_metadata_matches_the_reference() {
    let golden: Golden = load_golden("core", "antigravity_models.json");
    let mut report = Report::default();

    report.check(
        || "constants".into(),
        (
            ANTIGRAVITY_DEFAULT_MODEL_ID,
            ANTIGRAVITY_DEFAULT_REASONING,
            GOOGLE_DEFAULT_MODEL_ID,
        ),
        (
            golden.constants.default_model_id.as_str(),
            golden.constants.default_reasoning.as_str(),
            golden.constants.google_default_model_id.as_str(),
        ),
    );

    for case in &golden.parses {
        let models = parse_agy_models_output(&case.stdout);
        report.check(
            || format!("model count for {:?}", case.stdout),
            models.len(),
            case.models.len(),
        );
        for (index, (got, want)) in models.iter().zip(&case.models).enumerate() {
            report.check(
                || format!("model {index} of {:?}", case.stdout),
                json(got),
                want.model.clone(),
            );
            report.check(
                || format!("raw text of model {index} of {:?}", case.stdout),
                raw_text(got),
                want.raw_text.clone(),
            );
        }
        for (id, reasoning, want) in &case.selectors {
            report.check(
                || format!("selector {id:?} / {reasoning:?} in {:?}", case.stdout),
                get_agy_model_selector(id, reasoning.as_deref(), &models),
                want.clone(),
            );
        }
    }

    for case in &golden.catalog_queries {
        for (id, reasoning, want) in &case.queries {
            report.check(
                || format!("catalog selector {id:?} / {reasoning:?}"),
                get_agy_model_selector(id, reasoning.as_deref(), &case.models),
                want.clone(),
            );
        }
    }

    for migration in &golden.migrations {
        let got = migrate_antigravity_legacy_model_id(&migration.id);
        let mut record = ubume_json::Map::new();
        record.insert("modelId".into(), Value::String(got.model_id));
        if let Some(reasoning) = got.reasoning {
            record.insert("reasoning".into(), Value::String(reasoning));
        }
        report.check(
            || format!("migration of {:?}", migration.id),
            Value::Object(record),
            migration.result.clone(),
        );
    }

    for case in &golden.label_cases {
        for (id, want) in &case.labels {
            report.check(
                || format!("label of {id:?} among {} models", case.active.len()),
                antigravity_model_label(id, &case.active),
                want.clone(),
            );
        }
    }

    for case in &golden.efforts {
        let got = apply_agy_effort_metadata(&case.model, &case.output);
        report.check(
            || format!("effort metadata from {:?}", case.output),
            json(&got),
            case.result.clone(),
        );
        report.check(
            || format!("effort raw text from {:?}", case.output),
            raw_text(&got),
            case.raw_text.clone(),
        );
        report.check(
            || format!("effort output {:?} leaves the model as it is", case.output),
            agy_effort_metadata(&case.model, &case.output).is_none(),
            case.same,
        );
    }

    let runtime = resolve_runtime_config(&default_runtime_config(), Platform::Linux);
    for case in &golden.permissions {
        let mut request = ProviderChatRequest {
            model_descriptor: None,
            prompt: String::new(),
            prompt_policy: None,
            claude_command_path: None,
            antigravity_command_path: None,
            image_attachments: None,
            route: ProviderRoute {
                provider_id: ProviderId::Google,
                model_id: ANTIGRAVITY_DEFAULT_MODEL_ID.into(),
                backend_kind: ProviderBackendKind::AntigravityCliAuth,
                reasoning: None,
                local_backend: None,
            },
            runtime: runtime.clone(),
            workspace_root: "/tmp".into(),
            project_instructions: Tri::Absent,
            local_config: Tri::Absent,
            resolved_local_agent_config: None,
            run_intent: case.run_intent.as_deref().and_then(RunIntent::from_id),
            approval_surface: None,
            conversation_history: None,
            local_context_checkpoint: None,
            local_harness_session: None,
            native_sessions: None,
            provider_config: None,
        };
        request.runtime.mode = Mode::from_id(&case.mode).unwrap();
        report.check(
            || format!("permission mode for {:?} / {}", case.run_intent, case.mode),
            agy_permission_mode(&request).id(),
            case.result.as_str(),
        );
    }

    report.finish("antigravity_models");
}

/// What the catalog publishes for these models: `{ ...model, providerId, verifiedAt }`, written
/// in the key order of the provider's discovery (`parity` `published`).
fn published_text(mut models: Vec<ProviderModel>, provider: ProviderId) -> String {
    for model in &mut models {
        model.provider_id = Some(provider);
        model.verified_at = Some(1797768629252.0);
    }
    let mut value = ubume_json::to_value(&models).expect("models serialize");
    ubume_core::provider_runtime::types::order_models_value(provider.id(), &mut value);
    ubume_json::stringify(&value)
}

#[derive(Deserialize)]
struct Listings {
    listings: Vec<Listing>,
}

#[derive(Deserialize)]
struct Listing {
    stdout: String,
    text: String,
}

#[test]
fn published_models_are_written_in_the_reference_key_order() {
    let golden: Listings = load_golden("core", "antigravity_models.json");
    let mut report = Report::default();
    for case in &golden.listings {
        report.check(
            || format!("published models of {:?}", case.stdout),
            published_text(parse_agy_models_output(&case.stdout), ProviderId::Google),
            case.text.clone(),
        );
    }
    report.finish("antigravity listings");
}
