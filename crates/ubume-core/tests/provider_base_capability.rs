//! The reference's capability profile tests (`capabilityProfile.test.ts`), each on its own
//! cache.

use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::capability_profile::{
    CapabilityConfidence, CapabilitySource, LocalModelFamily, ModelCapabilityCache,
    ModelCapabilityProfile, ResolveModelCapabilityProfileOptions, detect_local_model_family,
};
use ubume_json::{Value, json};

fn config(value: Value) -> ProviderWorkspaceOverride {
    serde_json::from_value(value).unwrap()
}

fn resolve(
    cache: &ModelCapabilityCache,
    provider_id: ProviderId,
    model_id: &str,
    raw: Option<Value>,
    provider_config: Option<ProviderWorkspaceOverride>,
) -> ModelCapabilityProfile {
    cache.resolve(&ResolveModelCapabilityProfileOptions {
        provider_id,
        model_id,
        provider_config: provider_config.as_ref(),
        raw_metadata: raw.as_ref(),
        connection_key: None,
    })
}

fn local(model_id: &str, raw: Option<Value>) -> ModelCapabilityProfile {
    resolve(
        &ModelCapabilityCache::new(),
        ProviderId::Local,
        model_id,
        raw,
        None,
    )
}

#[test]
fn detects_deepseek_family_across_local_model_naming_variants() {
    for model_id in [
        "deepseek-r1",
        "DeepSeek-R1-Distill-Qwen-32B",
        "deepseek-r1-distill-llama-70b",
        "deepseek-v3",
        "deepseek-v3.1",
        "deepseek-v3.2",
        "deepseek-ai/DeepSeek-R1-Distill-Qwen-14B-GGUF",
        "bartowski/deepseek-v3-q4_k_m:latest",
    ] {
        assert_eq!(
            detect_local_model_family(model_id, None),
            Some(LocalModelFamily::Deepseek),
            "{model_id}"
        );
    }
    assert_eq!(detect_local_model_family("qwen/qwen3.6-27b", None), None);
    assert_eq!(
        detect_local_model_family("vendor/notdeepseekish-model", None),
        None
    );
}

#[test]
fn detects_deepseek_family_from_server_metadata_names() {
    let raw = json!({ "model_info": { "display_name": "DeepSeek_R1 Distill Qwen" } });
    assert_eq!(
        detect_local_model_family("opaque-local-id", Some(&raw)),
        Some(LocalModelFamily::Deepseek)
    );
}

#[test]
fn deepseek_family_defaults_fill_only_missing_capability_fields() {
    let profile = resolve(
        &ModelCapabilityCache::new(),
        ProviderId::Local,
        "deepseek-r1-distill-qwen-32b",
        Some(json!({ "supports_streaming": false })),
        Some(config(json!({
            "models": {
                "deepseek-r1-distill-qwen-32b": {
                    "supportsToolCalls": false,
                    "supportsSystemPrompt": false,
                    "maxOutputTokens": 4096
                }
            }
        }))),
    );
    assert_eq!(profile.family, Some(LocalModelFamily::Deepseek));
    assert_eq!(
        profile.supports_streaming,
        Some(false),
        "authoritative API metadata wins"
    );
    assert_eq!(
        profile.supports_tool_calls,
        Some(false),
        "config fills a missing API field before family defaults"
    );
    assert_eq!(profile.supports_system_prompt, Some(false));
    assert_eq!(profile.max_output_tokens, Some(4096));
    assert_eq!(profile.source, CapabilitySource::Api);
}

#[test]
fn deepseek_family_identity_never_certifies_streaming_or_native_tool_support() {
    let profile = local("vendor/deepseek-v3.2-q4_k_m:latest", None);
    assert_eq!(profile.family, Some(LocalModelFamily::Deepseek));
    assert_eq!(profile.supports_streaming, None);
    assert_eq!(profile.supports_tool_calls, None);
    assert_eq!(profile.supports_system_prompt, None);
    assert_eq!(profile.max_output_tokens, None);
    assert_eq!(profile.source, CapabilitySource::DetectedFamily);
}

#[test]
fn raw_api_supports_system_prompt_false_is_verified() {
    let profile = local(
        "test-model",
        Some(json!({ "id": "test-model", "supports_system_prompt": false })),
    );
    assert_eq!(profile.supports_system_prompt, Some(false));
    assert_eq!(profile.source, CapabilitySource::Api);
    assert_eq!(profile.confidence, CapabilityConfidence::Verified);
}

#[test]
fn raw_api_camel_case_supports_streaming_is_detected() {
    let profile = local(
        "test-model",
        Some(json!({ "id": "test-model", "supportsStreaming": true })),
    );
    assert_eq!(profile.supports_streaming, Some(true));
    assert_eq!(profile.source, CapabilitySource::Api);
}

#[test]
fn nested_model_info_supports_tool_calls_is_detected() {
    let profile = local(
        "test-model",
        Some(json!({
            "id": "test-model",
            "model_info": { "supports_tool_calls": true, "max_output_tokens": 2048 }
        })),
    );
    assert_eq!(profile.supports_tool_calls, Some(true));
    assert_eq!(profile.max_output_tokens, Some(2048));
    assert_eq!(profile.source, CapabilitySource::Api);
}

#[test]
fn raw_api_with_no_capability_fields_is_unknown() {
    let profile = local(
        "no-caps-model",
        Some(json!({ "id": "no-caps-model", "object": "model" })),
    );
    assert_eq!(profile.supports_system_prompt, None);
    assert_eq!(profile.supports_streaming, None);
    assert_eq!(profile.supports_tool_calls, None);
    assert_eq!(profile.max_output_tokens, None);
    assert_eq!(profile.source, CapabilitySource::Unknown);
    assert_eq!(profile.confidence, CapabilityConfidence::Unknown);
}

#[test]
fn config_override_applies_when_there_is_no_raw_metadata() {
    let profile = resolve(
        &ModelCapabilityCache::new(),
        ProviderId::Local,
        "config-model",
        None,
        Some(config(json!({
            "models": {
                "config-model": { "supportsSystemPrompt": false, "supportsStreaming": true }
            }
        }))),
    );
    assert_eq!(profile.supports_system_prompt, Some(false));
    assert_eq!(profile.supports_streaming, Some(true));
    assert_eq!(profile.source, CapabilitySource::Config);
    assert_eq!(profile.confidence, CapabilityConfidence::Configured);
}

/// The reference reads a string `"true"` as no value. Here the typed settings refuse it before
/// any profile is resolved, so it can never certify streaming either.
#[test]
fn config_override_rejects_non_boolean_string_values() {
    let parsed = serde_json::from_value::<ProviderWorkspaceOverride>(json!({
        "models": { "bad-model": { "supportsStreaming": "true" } }
    }));
    assert!(parsed.is_err());
    let profile = local("bad-model", None);
    assert_eq!(profile.supports_streaming, None);
    assert_eq!(profile.source, CapabilitySource::Unknown);
}

/// As above, a negative token count is refused by the typed settings.
#[test]
fn config_override_max_output_tokens_applies_and_negative_is_rejected() {
    let valid = resolve(
        &ModelCapabilityCache::new(),
        ProviderId::Local,
        "model-a",
        None,
        Some(config(
            json!({ "models": { "model-a": { "maxOutputTokens": 4096 } } }),
        )),
    );
    assert_eq!(valid.max_output_tokens, Some(4096));
    assert_eq!(valid.source, CapabilitySource::Config);

    let parsed = serde_json::from_value::<ProviderWorkspaceOverride>(json!({
        "models": { "model-b": { "maxOutputTokens": -1 } }
    }));
    assert!(parsed.is_err());
    let invalid = local("model-b", None);
    assert_eq!(invalid.max_output_tokens, None);
    assert_eq!(invalid.source, CapabilitySource::Unknown);
}

#[test]
fn known_registry_is_initially_empty() {
    let profile = resolve(
        &ModelCapabilityCache::new(),
        ProviderId::Google,
        "gemini-2.5-pro",
        None,
        None,
    );
    assert_eq!(profile.source, CapabilitySource::Unknown);
    assert_eq!(profile.supports_streaming, None);
    assert_eq!(profile.supports_tool_calls, None);
}

#[test]
fn raw_api_for_non_local_providers_is_unknown() {
    let profile = resolve(
        &ModelCapabilityCache::new(),
        ProviderId::Anthropic,
        "claude-sonnet-4-6",
        Some(json!({ "id": "claude-sonnet-4-6", "supports_streaming": true })),
        None,
    );
    assert_eq!(profile.source, CapabilitySource::Unknown);
    assert_eq!(profile.supports_streaming, None);
}

#[test]
fn capability_cache_is_upgraded_from_unknown_when_raw_api_metadata_arrives() {
    let cache = ModelCapabilityCache::new();
    let first = resolve(&cache, ProviderId::Local, "upgrade-model", None, None);
    let second = resolve(
        &cache,
        ProviderId::Local,
        "upgrade-model",
        Some(json!({ "id": "upgrade-model", "supports_tool_calls": false })),
        None,
    );
    let third = resolve(&cache, ProviderId::Local, "upgrade-model", None, None);
    assert_eq!(first.source, CapabilitySource::Unknown);
    assert_eq!(first.supports_tool_calls, None);
    assert_eq!(second.source, CapabilitySource::Api);
    assert_eq!(second.supports_tool_calls, Some(false));
    assert_eq!(third.source, CapabilitySource::Api);
    assert_eq!(third.supports_tool_calls, Some(false));
}

#[test]
fn clearing_the_cache_resets_all_cached_profiles() {
    let cache = ModelCapabilityCache::new();
    let first = resolve(
        &cache,
        ProviderId::Local,
        "clear-test-model",
        Some(json!({ "id": "clear-test-model", "supports_streaming": true })),
        None,
    );
    assert_eq!(first.supports_streaming, Some(true));
    cache.clear();
    let second = resolve(&cache, ProviderId::Local, "clear-test-model", None, None);
    assert_eq!(second.supports_streaming, None);
    assert_eq!(second.source, CapabilitySource::Unknown);
}

#[test]
fn tool_use_capability_sets_supports_tool_calls() {
    let profile = local(
        "gemma-tools",
        Some(json!({ "id": "gemma-tools", "capabilities": ["tool_use"] })),
    );
    assert_eq!(profile.supports_tool_calls, Some(true));
    assert_eq!(profile.source, CapabilitySource::Api);
    assert_eq!(profile.confidence, CapabilityConfidence::Verified);
}

#[test]
fn vision_capability_without_tool_use_leaves_tool_calls_unknown() {
    let profile = local(
        "vision-only",
        Some(json!({ "id": "vision-only", "capabilities": ["vision"] })),
    );
    assert_eq!(profile.supports_tool_calls, None);
    assert_eq!(profile.source, CapabilitySource::Unknown);
}

#[test]
fn empty_capabilities_leave_everything_unknown() {
    let profile = local(
        "no-caps",
        Some(json!({ "id": "no-caps", "capabilities": [] })),
    );
    assert_eq!(profile.supports_tool_calls, None);
    assert_eq!(profile.source, CapabilitySource::Unknown);
}

#[test]
fn vlm_type_alone_does_not_set_supports_vision() {
    let profile = local(
        "vlm-model",
        Some(json!({ "id": "vlm-model", "type": "vlm", "capabilities": ["tool_use"] })),
    );
    assert_eq!(profile.supports_vision, None);
    assert_eq!(profile.supports_tool_calls, Some(true));
}

#[test]
fn full_lm_studio_fixture() {
    let profile = local(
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
    assert_eq!(profile.supports_tool_calls, Some(true));
    assert_eq!(profile.supports_vision, None);
    assert_eq!(profile.source, CapabilitySource::Api);
}

#[test]
fn token_counts_beyond_sixty_four_bits_count_as_not_reported() {
    // DIVERGENCES.md, entry 24: the reference keeps such a number.
    let reported = |limit: Value| {
        local(
            "vendor/model",
            Some(json!({ "id": "vendor/model", "max_output_tokens": limit })),
        )
        .max_output_tokens
    };
    assert_eq!(reported(json!(8192)), Some(8192));
    // Read as a double, as in JavaScript: 2^53 + 1 is 2^53.
    assert_eq!(
        reported(json!(9_007_199_254_740_993_u64)),
        Some(9_007_199_254_740_992)
    );
    assert_eq!(reported(json!(1e21)), None);
}
