//! The reference's context metadata tests (`contextMetadata.test.ts`), each on its own cache.

use ubume_core::ManualClock;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::context_metadata::{
    ContextConfidence, ContextLengthSource, ContextMetadataCache, ModelContextMetadata, ModelSpec,
    PendingModelSpecStatus, ResolveModelContextLengthOptions, context_metadata_to_model_spec,
    format_context_compact, format_context_length, format_context_meter,
};
use ubume_json::{Value, json};

fn options<'a>(
    provider_id: ProviderId,
    model_id: &'a str,
    raw: Option<&'a Value>,
    provider_config: Option<&'a ProviderWorkspaceOverride>,
) -> ResolveModelContextLengthOptions<'a> {
    ResolveModelContextLengthOptions {
        provider_id,
        model_id,
        provider_config,
        raw_metadata: raw,
        connection_key: None,
    }
}

fn resolve(provider_id: ProviderId, model_id: &str, raw: Option<Value>) -> ModelContextMetadata {
    ContextMetadataCache::new().resolve(&options(provider_id, model_id, raw.as_ref(), None))
}

fn resolve_with_config(model_id: &str, raw: Option<Value>, config: Value) -> ModelContextMetadata {
    let config: ProviderWorkspaceOverride = serde_json::from_value(config).unwrap();
    ContextMetadataCache::new().resolve(&options(
        ProviderId::Local,
        model_id,
        raw.as_ref(),
        Some(&config),
    ))
}

fn spec(metadata: &ModelContextMetadata) -> ModelSpec {
    context_metadata_to_model_spec(metadata, &ManualClock::new(1_000.0))
}

#[test]
fn local_context_length_metadata_is_verified_api_context() {
    let metadata = resolve(
        ProviderId::Local,
        "google/gemma-4-26b-a4b",
        Some(json!({ "id": "google/gemma-4-26b-a4b", "context_length": 8192 })),
    );
    assert_eq!(metadata.context_length, Some(8192));
    assert_eq!(metadata.source, ContextLengthSource::Api);
    assert_eq!(metadata.confidence, ContextConfidence::Verified);
    assert_eq!(metadata.raw_field.as_deref(), Some("context_length"));
}

#[test]
fn local_nested_context_metadata_is_detected() {
    let metadata = resolve(
        ProviderId::Local,
        "local-model",
        Some(json!({ "id": "local-model", "model_info": { "max_context_length": 32768 } })),
    );
    assert_eq!(metadata.context_length, Some(32768));
    assert_eq!(metadata.source, ContextLengthSource::Api);
    assert_eq!(
        metadata.raw_field.as_deref(),
        Some("model_info.max_context_length")
    );
}

#[test]
fn local_models_without_context_metadata_are_unknown() {
    let metadata = resolve(
        ProviderId::Local,
        "google/gemma-4-26b-a4b",
        Some(json!({ "id": "google/gemma-4-26b-a4b" })),
    );
    assert_eq!(metadata.context_length, None);
    assert_eq!(metadata.source, ContextLengthSource::Unknown);
    assert_eq!(metadata.confidence, ContextConfidence::Unknown);
    assert!(
        metadata
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("did not include context length metadata")
    );
    assert_eq!(
        format_context_length(metadata.context_length.map(|n| n as f64)),
        "Unknown"
    );
}

#[test]
fn config_override_supplies_context_length_when_api_metadata_is_unknown() {
    let metadata = resolve_with_config(
        "google/gemma-4-26b-a4b",
        Some(json!({ "id": "google/gemma-4-26b-a4b" })),
        json!({ "models": { "google/gemma-4-26b-a4b": { "contextLength": 8192 } } }),
    );
    assert_eq!(metadata.context_length, Some(8192));
    assert_eq!(metadata.source, ContextLengthSource::Config);
    assert_eq!(metadata.confidence, ContextConfidence::Configured);
}

#[test]
fn invalid_config_context_length_is_rejected_as_unknown() {
    let metadata = resolve_with_config(
        "bad-model",
        None,
        json!({ "models": { "bad-model": { "contextLength": 0 } } }),
    );
    assert_eq!(metadata.context_length, None);
    assert_eq!(metadata.source, ContextLengthSource::Unknown);
    assert!(
        metadata
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Invalid configured contextLength")
    );
}

#[test]
fn known_registry_values_are_exact_provider_model_matches_only() {
    let cache = ContextMetadataCache::new();
    let exact = cache.resolve(&options(ProviderId::Google, "gemini-2.5-flash", None, None));
    let unknown = cache.resolve(&options(
        ProviderId::Google,
        "gemini-2.5-flash-custom",
        None,
        None,
    ));
    let gemini3 = cache.resolve(&options(
        ProviderId::Google,
        "gemini-3-flash-preview",
        None,
        None,
    ));
    assert_eq!(exact.context_length, Some(1_048_576));
    assert_eq!(exact.source, ContextLengthSource::KnownRegistry);
    assert_eq!(exact.confidence, ContextConfidence::Known);
    assert_eq!(unknown.context_length, None);
    assert_eq!(gemini3.context_length, Some(1_048_576));
    assert_eq!(gemini3.source, ContextLengthSource::KnownRegistry);
}

#[test]
fn unknown_context_converts_to_a_model_spec_without_fake_percentage_inputs() {
    let metadata = resolve(ProviderId::Local, "unknown-local-model", None);
    match spec(&metadata) {
        ModelSpec::Pending(pending) => assert_eq!(pending.status, PendingModelSpecStatus::Unknown),
        other => panic!("expected an unknown spec, got {other:?}"),
    }
}

#[test]
fn context_metadata_cache_is_upgraded_from_unknown_when_raw_api_metadata_arrives() {
    let cache = ContextMetadataCache::new();
    let first = cache.resolve_cached(&options(
        ProviderId::Local,
        "cached-local-model",
        None,
        None,
    ));
    let raw = json!({ "id": "cached-local-model", "n_ctx": 4096 });
    let second = cache.resolve(&options(
        ProviderId::Local,
        "cached-local-model",
        Some(&raw),
        None,
    ));
    let third = cache.resolve_cached(&options(
        ProviderId::Local,
        "cached-local-model",
        None,
        None,
    ));
    assert_eq!(first.context_length, None);
    assert_eq!(second.context_length, Some(4096));
    assert_eq!(third.context_length, Some(4096));
}

#[test]
fn loaded_context_length_takes_priority_and_uses_the_lmstudio_source() {
    let metadata = resolve(
        ProviderId::Local,
        "google/gemma-4-26b-a4b",
        Some(json!({
            "id": "google/gemma-4-26b-a4b",
            "loaded_context_length": 64000,
            "max_context_length": 262144
        })),
    );
    assert_eq!(metadata.context_length, Some(64000));
    assert_eq!(metadata.source, ContextLengthSource::LmstudioApi);
    assert_eq!(metadata.raw_field.as_deref(), Some("loaded_context_length"));
    assert_eq!(metadata.confidence, ContextConfidence::Verified);
}

#[test]
fn max_context_length_alone_uses_the_api_source() {
    let metadata = resolve(
        ProviderId::Local,
        "test-model",
        Some(json!({ "id": "test-model", "max_context_length": 262144 })),
    );
    assert_eq!(metadata.context_length, Some(262144));
    assert_eq!(metadata.source, ContextLengthSource::Api);
    assert_eq!(metadata.raw_field.as_deref(), Some("max_context_length"));
}

#[test]
fn full_lm_studio_fixture_uses_loaded_context_length() {
    let metadata = resolve(
        ProviderId::Local,
        "google/gemma-4-26b-a4b",
        Some(json!({
            "id": "google/gemma-4-26b-a4b",
            "object": "model",
            "type": "vlm",
            "publisher": "google",
            "arch": "gemma4",
            "compatibility_type": "gguf",
            "quantization": "Q4_K_M",
            "state": "loaded",
            "max_context_length": 262144,
            "loaded_context_length": 64000,
            "capabilities": ["tool_use"]
        })),
    );
    assert_eq!(metadata.context_length, Some(64000));
    assert_eq!(metadata.source, ContextLengthSource::LmstudioApi);
    assert_eq!(metadata.raw_field.as_deref(), Some("loaded_context_length"));
}

#[test]
fn context_meter_formats() {
    assert_eq!(
        format_context_meter(Some(0.0), Some(64000.0)),
        "0 / 64,000 · 0%"
    );
    assert_eq!(
        format_context_meter(Some(640.0), Some(64000.0)),
        "640 / 64,000 · 1%"
    );
    assert_eq!(
        format_context_meter(Some(32000.0), Some(64000.0)),
        "32,000 / 64,000 · 50%"
    );
    // The reference's `null` and `undefined` usage are both "no value" here.
    assert_eq!(format_context_meter(None, Some(64000.0)), "0 / 64,000 · 0%");
    assert_eq!(format_context_meter(Some(0.0), None), "Unknown");
    assert_eq!(format_context_meter(Some(32000.0), None), "Unknown");
}

#[test]
fn gemini_3_registry_entries() {
    for model_id in ["gemini-3.1-pro-preview", "gemini-3.1-flash-lite-preview"] {
        let metadata = resolve(ProviderId::Google, model_id, None);
        assert_eq!(metadata.context_length, Some(1_048_576), "{model_id}");
        assert_eq!(metadata.source, ContextLengthSource::KnownRegistry);
        assert_eq!(metadata.confidence, ContextConfidence::Known);
    }
}

#[test]
fn anthropic_aliases_remain_unknown_without_discovered_version_metadata() {
    for alias in ["sonnet", "opus", "haiku"] {
        let metadata = resolve(ProviderId::Anthropic, alias, None);
        assert_eq!(metadata.context_length, None, "{alias}");
        assert_eq!(metadata.source, ContextLengthSource::Unknown);
        assert_eq!(metadata.confidence, ContextConfidence::Unknown);
        assert_eq!(metadata.model_id, alias);
    }
}

#[test]
fn deepseek_family_detection_does_not_replace_authoritative_context_metadata() {
    let metadata = resolve_with_config(
        "deepseek-ai/DeepSeek-R1-Distill-Qwen-32B-GGUF",
        Some(json!({ "loaded_context_length": 32768 })),
        json!({
            "models": { "deepseek-ai/DeepSeek-R1-Distill-Qwen-32B-GGUF": { "contextLength": 16384 } }
        }),
    );
    assert_eq!(metadata.context_length, Some(32768));
    assert_eq!(metadata.source, ContextLengthSource::LmstudioApi);
}

#[test]
fn anthropic_canonical_ids_resolve_and_unknown_ids_do_not() {
    let metadata = resolve(ProviderId::Anthropic, "claude-sonnet-4-6", None);
    assert_eq!(metadata.context_length, Some(200_000));
    assert_eq!(metadata.source, ContextLengthSource::KnownRegistry);
    assert_eq!(metadata.model_id, "claude-sonnet-4-6");
    let unknown = resolve(ProviderId::Anthropic, "claude-unknown-model", None);
    assert_eq!(unknown.context_length, None);
    assert_eq!(unknown.source, ContextLengthSource::Unknown);
}

#[test]
fn context_is_resolved_from_a_nested_raw_loaded_context_length() {
    let metadata = resolve(
        ProviderId::Local,
        "google/gemma-4-26b-a4b",
        Some(json!({
            "id": "google/gemma-4-26b-a4b",
            "modelId": "google/gemma-4-26b-a4b",
            "label": "google/gemma-4-26b-a4b",
            "source": "discovered",
            "raw": {
                "id": "google/gemma-4-26b-a4b",
                "loaded_context_length": 64000,
                "max_context_length": 262144,
                "capabilities": ["tool_use"]
            }
        })),
    );
    assert_eq!(metadata.context_length, Some(64000));
    assert_eq!(metadata.source, ContextLengthSource::LmstudioApi);
}

#[test]
fn openai_model_ids_are_normalized_for_the_registry() {
    for (model_id, length) in [
        ("GPT-5.5", 1_048_576),
        ("GPT-5 Codex", 400_000),
        ("gpt-5.4", 400_000),
        ("gpt-5.4-mini", 200_000),
    ] {
        let metadata = resolve(ProviderId::Openai, model_id, None);
        assert_eq!(metadata.context_length, Some(length), "{model_id}");
        assert_eq!(metadata.source, ContextLengthSource::KnownRegistry);
        assert_eq!(metadata.confidence, ContextConfidence::Estimated);
        assert_eq!(metadata.model_id, model_id);
    }
    let unknown = resolve(ProviderId::Openai, "gpt-5-unknown", None);
    assert_eq!(unknown.context_length, None);
    assert_eq!(unknown.source, ContextLengthSource::Unknown);
}

#[test]
fn estimated_confidence_marks_the_spec_as_estimated() {
    match spec(&resolve(ProviderId::Openai, "gpt-5.4", None)) {
        ModelSpec::Verified(verified) => assert_eq!(verified.is_estimated, Some(true)),
        other => panic!("expected a verified spec, got {other:?}"),
    }
    match spec(&resolve(ProviderId::Google, "gemini-2.5-flash", None)) {
        ModelSpec::Verified(verified) => assert_ne!(verified.is_estimated, Some(true)),
        other => panic!("expected a verified spec, got {other:?}"),
    }
}

#[test]
fn compact_context_formats() {
    assert_eq!(format_context_compact(1_048_576.0), "1.0M");
    assert_eq!(format_context_compact(400_000.0), "400K");
    assert_eq!(format_context_compact(200_000.0), "200K");
    assert_eq!(format_context_compact(128_000.0), "128K");
    assert_eq!(format_context_compact(512.0), "512");
}
