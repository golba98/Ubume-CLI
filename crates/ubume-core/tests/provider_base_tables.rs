//! Replays the provider tables against the reference (`parity/core/provider_base_models.ts`):
//! the feature matrix, Claude Code effort levels, the Codex capability conversion, the
//! Anthropic fallback models, the local interaction mode, saved provider identity and the
//! local backend rule.

use serde::Deserialize;
use ubume_core::ManualClock;
use ubume_core::models::codex_model_capabilities::ReasoningEffortCapability;
use ubume_core::provider_launcher::local_backend::resolve_local_backend;
use ubume_core::provider_launcher::provider_identity::{
    LEGACY_GOOGLE_MESSAGE, resolve_provider_identity,
};
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderId, ProviderInteractionMode, ProviderWorkspaceConfig,
};
use ubume_core::provider_runtime::feature_capabilities::{
    PROVIDER_FEATURES, provider_feature_capabilities,
};
use ubume_core::provider_runtime::local_interaction::local_interaction_mode;
use ubume_core::provider_runtime::models::{
    anthropic_fallback_models, claude_code_effort_levels, get_claude_code_effort_levels,
    get_known_claude_code_effort, provider_models_to_codex_capabilities,
};
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderModel};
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
struct MatrixRow {
    provider: String,
    backend: String,
    variant: usize,
    mode: Option<String>,
    features: Vec<(String, String, usize)>,
}

#[derive(Deserialize)]
struct Effort {
    levels: Vec<String>,
    default: String,
}

#[derive(Deserialize)]
struct EffortCase {
    id: String,
    effort: Option<Effort>,
}

#[derive(Deserialize)]
struct Conversion {
    models: Vec<Value>,
    current: String,
    result: Value,
}

#[derive(Deserialize)]
struct LevelsCase {
    ids: Vec<String>,
    levels: Vec<ReasoningEffortCapability>,
}

#[derive(Deserialize)]
struct InteractionCase {
    configured: Option<String>,
    tools: Value,
    mode: String,
}

#[derive(Deserialize)]
struct IdentityCase {
    #[serde(rename = "providerId")]
    provider_id: Option<String>,
    #[serde(rename = "backendKind")]
    backend_kind: Option<String>,
    explicit: bool,
    result: Option<String>,
}

#[derive(Deserialize)]
struct BackendCase {
    config: ProviderWorkspaceConfig,
    route: Option<String>,
    result: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    now: f64,
    reasons: Vec<String>,
    variants: Vec<Option<ProviderModel>>,
    matrix: Vec<MatrixRow>,
    efforts: Vec<EffortCase>,
    conversions: Vec<Conversion>,
    effort_levels: Vec<LevelsCase>,
    fallback_models: Vec<Value>,
    claude_effort_levels: Vec<ReasoningEffortCapability>,
    interactions: Vec<InteractionCase>,
    identities: Vec<IdentityCase>,
    backends: Vec<BackendCase>,
    legacy_google_message: String,
    features: Vec<String>,
}

#[test]
fn provider_tables_match_the_reference() {
    let golden: Golden = load_golden("core", "provider_base_tables.json");
    let mut report = Report::default();
    report.check(
        || "feature order".into(),
        PROVIDER_FEATURES
            .iter()
            .map(|feature| feature.id().to_string())
            .collect::<Vec<_>>(),
        golden.features.clone(),
    );
    for row in &golden.matrix {
        let provider = ProviderId::from_id(&row.provider).unwrap();
        let backend = ProviderBackendKind::from_id(&row.backend).unwrap();
        let mode = row
            .mode
            .as_deref()
            .map(|mode| ProviderInteractionMode::from_id(mode).unwrap());
        let model = golden.variants[row.variant].as_ref();
        let got: Vec<(String, String, String)> =
            provider_feature_capabilities(provider, backend, model, mode)
                .values()
                .map(|capability| {
                    (
                        capability.support.id().to_string(),
                        capability.source.id().to_string(),
                        capability.reason.clone(),
                    )
                })
                .collect();
        let want: Vec<(String, String, String)> = row
            .features
            .iter()
            .map(|(support, source, reason)| {
                (
                    support.clone(),
                    source.clone(),
                    golden.reasons[*reason].clone(),
                )
            })
            .collect();
        report.check(
            || {
                format!(
                    "matrix {} {} variant {} {:?}",
                    row.provider, row.backend, row.variant, row.mode
                )
            },
            got,
            want,
        );
    }
    for case in &golden.efforts {
        let got =
            get_known_claude_code_effort(&case.id).map(|effort| (effort.levels, effort.default));
        let want = case
            .effort
            .as_ref()
            .map(|effort| (effort.levels.clone(), effort.default.clone()));
        report.check(|| format!("effort {:?}", case.id), got, want);
    }
    let clock = ManualClock::new(golden.now);
    for (index, case) in golden.conversions.iter().enumerate() {
        let models: Vec<ProviderModel> = case
            .models
            .iter()
            .map(|model| serde_json::from_value(model.clone()).unwrap())
            .collect();
        let got = ubume_json::to_value(&provider_models_to_codex_capabilities(
            &models,
            &case.current,
            &clock,
        ))
        .unwrap();
        report.check(
            || format!("conversion {index} current {:?}", case.current),
            numbers_as_doubles(&got),
            numbers_as_doubles(&case.result),
        );
    }
    for case in &golden.effort_levels {
        let mut levels = get_claude_code_effort_levels(&case.ids);
        // Only Ubume has a name for no level.
        for level in levels.iter_mut().filter(|level| level.id.is_empty()) {
            assert_eq!(std::mem::take(&mut level.label), "Default");
        }
        report.check(
            || format!("effort levels {:?}", case.ids),
            levels,
            case.levels.clone(),
        );
    }
    report.check(
        || "fallback models".into(),
        anthropic_fallback_models()
            .iter()
            .map(|model| ubume_json::to_value(model).unwrap())
            .collect::<Vec<_>>(),
        golden.fallback_models.clone(),
    );
    report.check(
        || "Claude Code effort levels".into(),
        claude_code_effort_levels(),
        golden.claude_effort_levels.clone(),
    );
    for case in &golden.interactions {
        let configured = case
            .configured
            .as_deref()
            .map(|mode| ProviderInteractionMode::from_id(mode).unwrap());
        report.check(
            || format!("interaction {:?} {:?}", case.configured, case.tools),
            local_interaction_mode(configured, case.tools.as_bool()).id(),
            case.mode.as_str(),
        );
    }
    for case in &golden.identities {
        report.check(
            || {
                format!(
                    "identity {:?} {:?} {}",
                    case.provider_id, case.backend_kind, case.explicit
                )
            },
            resolve_provider_identity(
                case.provider_id.as_deref(),
                case.backend_kind.as_deref(),
                case.explicit,
            ),
            case.result.clone(),
        );
    }
    for case in &golden.backends {
        let route = case
            .route
            .as_deref()
            .map(|route| LocalBackendId::from_id(route).unwrap());
        report.check(
            || format!("backend {:?} {:?}", case.config, case.route),
            resolve_local_backend(&case.config, route).id(),
            case.result.as_str(),
        );
    }
    report.check(
        || "legacy Google message".into(),
        LEGACY_GOOGLE_MESSAGE,
        golden.legacy_google_message.as_str(),
    );
    report.finish("provider_base_tables");
}
