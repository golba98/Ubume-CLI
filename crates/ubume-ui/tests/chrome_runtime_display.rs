//! Replays the runtime display goldens dumped by `parity/ui/chrome_runtime_display.ts`, and
//! ports the reference's `runtimeDisplay.test.ts`.

use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::clock::ManualClock;
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapability, ModelCapabilitySource, ReasoningEffortCapability,
};
use ubume_core::provider_launcher::types::{ProviderId, ProviderInteractionMode};
use ubume_core::provider_runtime::context_metadata::{
    ContextConfidence, ContextLengthSource, ModelContextMetadata, ModelSpec,
};
use ubume_core::provider_runtime::types::{
    ActiveProviderRoute, ProviderBackendKind, ProviderModel,
};
use ubume_json::Tri;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::runtime_display::{
    ActiveRuntimeDisplay, ActiveRuntimeDisplayInput, build_active_runtime_display,
    get_mode_display_spec, runtime_display_to_summary,
};
use ubume_ui::theme::Theme;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InputJson {
    route: ActiveProviderRoute,
    mode: String,
    tokens_used: f64,
    #[serde(default)]
    model_capability: Option<CodexModelCapability>,
    #[serde(default)]
    context_metadata: Option<ModelContextMetadata>,
    #[serde(default)]
    is_local_runtime: bool,
    #[serde(default)]
    connection_key: Option<String>,
    #[serde(default)]
    local_interaction: Option<String>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
struct DisplayJson {
    provider_label: String,
    model_only_display: String,
    model_display: String,
    footer_model_display: String,
    context_display: String,
    show_context: bool,
    mode_label: String,
    model_spec: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    input: InputJson,
    antigravity_models: Vec<ProviderModel>,
    display: DisplayJson,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct SummaryJson {
    provider_label: String,
    model: String,
    model_label: Option<String>,
    reasoning_label: String,
    context_label: Option<String>,
    mode_label: String,
    sandbox_label: String,
    approval_label: String,
    network_label: String,
    writable_roots_label: String,
}

impl SummaryJson {
    fn summary(&self) -> RuntimeSummary {
        RuntimeSummary {
            provider_label: self.provider_label.clone(),
            model: self.model.clone(),
            model_label: self.model_label.clone(),
            reasoning_label: self.reasoning_label.clone(),
            context_label: self.context_label.clone(),
            mode_label: self.mode_label.clone(),
            sandbox_label: self.sandbox_label.clone(),
            approval_label: self.approval_label.clone(),
            network_label: self.network_label.clone(),
            writable_roots_label: self.writable_roots_label.clone(),
        }
    }
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
struct ModeSpecJson {
    label: String,
    ring_glyph: String,
    ring_color: Option<String>,
    ring_fill: Option<String>,
    icon_color: Option<String>,
    label_color: Option<String>,
    label_bold: bool,
    ring_bold: bool,
}

#[derive(Deserialize)]
struct ModeCase {
    theme: String,
    mode: String,
    spec: ModeSpecJson,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    now: f64,
    base: SummaryJson,
    cases: Vec<Case>,
    summaries: Vec<SummaryJson>,
    mode_specs: Vec<ModeCase>,
}

fn build(case: &Case, clock: &ManualClock) -> ActiveRuntimeDisplay {
    let input = &case.input;
    build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            route: &input.route,
            mode: &input.mode,
            tokens_used: input.tokens_used,
            model_capability: input.model_capability.as_ref(),
            context_metadata: input.context_metadata.as_ref(),
            is_local_runtime: input.is_local_runtime,
            connection_key: input.connection_key.as_deref(),
            local_interaction: input
                .local_interaction
                .as_deref()
                .map(|mode| ProviderInteractionMode::from_id(mode).expect("a mode")),
            antigravity_models: &case.antigravity_models,
        },
        clock,
    )
}

/// A JSON value with its numbers as JavaScript holds them, so `1.0` and `1` compare equal.
fn js_value(mut value: Value) -> Value {
    ubume_json::normalize(&mut value);
    value
}

fn as_json(display: &ActiveRuntimeDisplay) -> DisplayJson {
    DisplayJson {
        provider_label: display.provider_label.clone(),
        model_only_display: display.model_only_display.clone(),
        model_display: display.model_display.clone(),
        footer_model_display: display.footer_model_display.clone(),
        context_display: display.context_display.clone(),
        show_context: display.show_context,
        mode_label: display.mode_label.clone(),
        model_spec: js_value(serde_json::to_value(&display.model_spec).expect("a model spec")),
    }
}

#[test]
fn runtime_display_matches_the_reference() {
    let golden: Golden = load_golden("ui", "chrome_runtime_display.json");
    let clock = ManualClock::new(golden.now);
    let mut report = Report::default();
    let mut built = Vec::new();
    for (index, case) in golden.cases.iter().enumerate() {
        let display = build(case, &clock);
        report.check(
            || {
                format!(
                    "case {index}: {}",
                    serde_json::to_string(&case.input.route).unwrap()
                )
            },
            as_json(&display),
            DisplayJson {
                model_spec: js_value(case.display.model_spec.clone()),
                ..case.display.clone()
            },
        );
        built.push(display);
    }
    let base = golden.base.summary();
    for (index, want) in golden.summaries.iter().enumerate() {
        report.check(
            || format!("summary {index}"),
            runtime_display_to_summary(&built[index], &base),
            want.summary(),
        );
    }
    for case in &golden.mode_specs {
        let theme = Theme::built_in(&case.theme).expect("a built-in theme");
        let spec = get_mode_display_spec(&case.mode, theme);
        report.check(
            || format!("mode {} {}", case.theme, case.mode),
            ModeSpecJson {
                label: spec.label,
                ring_glyph: spec.ring_glyph.to_string(),
                ring_color: spec.ring_color,
                ring_fill: spec.ring_fill,
                icon_color: spec.icon_color,
                label_color: spec.label_color,
                label_bold: spec.label_bold,
                ring_bold: spec.ring_bold,
            },
            case.spec.clone(),
        );
    }
    report.finish("runtime display");
}

// ---- The reference's runtimeDisplay.test.ts ----

fn capability(model: &str, label: &str) -> CodexModelCapability {
    CodexModelCapability {
        id: model.to_string(),
        model: model.to_string(),
        label: label.to_string(),
        description: None,
        available: true,
        hidden: false,
        is_default: true,
        default_reasoning_level: None,
        supported_reasoning_levels: Some(
            ["low", "medium", "high"]
                .iter()
                .map(|id| ReasoningEffortCapability {
                    id: id.to_string(),
                    label: id.to_string(),
                    description: None,
                })
                .collect(),
        ),
        reasoning_level_count: None,
        reasoning_control: None,
        reasoning_preference: None,
        source: ModelCapabilitySource::Runtime,
        raw: Value::Null,
    }
}

fn context(
    route: &ActiveProviderRoute,
    context_length: Option<u64>,
    confidence: ContextConfidence,
) -> ModelContextMetadata {
    ModelContextMetadata {
        provider_id: route.provider_id,
        model_id: route.model_id.clone(),
        connection_key: None,
        context_length,
        source: if context_length.is_none() {
            ContextLengthSource::Unknown
        } else {
            ContextLengthSource::KnownRegistry
        },
        confidence: if context_length.is_none() {
            ContextConfidence::Unknown
        } else {
            confidence
        },
        raw: Tri::Absent,
        raw_field: None,
        error: None,
    }
}

fn route(
    provider_id: ProviderId,
    model_id: &str,
    backend_kind: ProviderBackendKind,
    reasoning: Option<&str>,
) -> ActiveProviderRoute {
    ActiveProviderRoute {
        provider_id,
        model_id: model_id.to_string(),
        backend_kind,
        reasoning: reasoning.map(str::to_string),
        local_backend: None,
    }
}

fn input(route: &ActiveProviderRoute, tokens_used: f64) -> ActiveRuntimeDisplayInput<'_> {
    ActiveRuntimeDisplayInput {
        route,
        mode: "full-auto",
        tokens_used,
        model_capability: None,
        context_metadata: None,
        is_local_runtime: false,
        connection_key: None,
        local_interaction: None,
        antigravity_models: &[],
    }
}

fn clock() -> ManualClock {
    ManualClock::new(0.0)
}

#[test]
fn claude_route_display_uses_claude_model_and_context_not_stale_gemini() {
    let route = route(
        ProviderId::Anthropic,
        "sonnet",
        ProviderBackendKind::ClaudeCodeAuth,
        Some("low"),
    );
    let capability = capability("sonnet", "Sonnet 4.6");
    let context = context(&route, Some(200_000), ContextConfidence::Known);
    let display = build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            model_capability: Some(&capability),
            context_metadata: Some(&context),
            ..input(&route, 0.0)
        },
        &clock(),
    );
    assert_eq!(display.provider_label, "Claude Code CLI");
    assert_eq!(
        display.model_display,
        "Claude Code CLI / Sonnet 4.6 / reasoning: Low"
    );
    assert_eq!(
        display.footer_model_display,
        "Claude Code CLI / Sonnet 4.6 (Low)"
    );
    assert_eq!(display.context_display, "");
    assert!(!display.show_context);
    assert!(!display.model_display.to_lowercase().contains("gemini"));
    assert!(!display.model_display.to_lowercase().contains("openai"));
}

#[test]
fn google_route_display_uses_google_model_and_estimated_context() {
    let route = route(
        ProviderId::Google,
        "gemini-3.5-flash",
        ProviderBackendKind::AntigravityCliAuth,
        None,
    );
    let context = context(&route, Some(1_048_576), ContextConfidence::Estimated);
    let display = build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            context_metadata: Some(&context),
            ..input(&route, 12_400.0)
        },
        &clock(),
    );
    assert_eq!(display.model_display, "Google / Gemini 3.5 Flash");
    assert_eq!(display.footer_model_display, "Google / Gemini 3.5 Flash");
    assert_eq!(display.context_display, "");
    assert!(!display.model_display.to_lowercase().contains("claude"));
}

#[test]
fn openai_route_display_uses_openai_model_and_unknown_context_without_stale_claude() {
    let route = route(
        ProviderId::Openai,
        "gpt-5.4-mini",
        ProviderBackendKind::CodexCliAuth,
        Some("medium"),
    );
    let stale_route = self::route(
        ProviderId::Anthropic,
        "sonnet",
        ProviderBackendKind::ClaudeCodeAuth,
        None,
    );
    let stale = context(&stale_route, Some(200_000), ContextConfidence::Known);
    let display = build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            context_metadata: Some(&stale),
            ..input(&route, 0.0)
        },
        &clock(),
    );
    assert_eq!(
        display.model_display,
        "OpenAI Codex CLI / gpt-5.4-mini / reasoning: Medium"
    );
    assert_eq!(
        display.footer_model_display,
        "OpenAI Codex CLI / gpt-5.4-mini (Medium)"
    );
    assert_eq!(display.context_display, "");
    assert!(matches!(display.model_spec, ModelSpec::Pending(_)));
    assert_eq!(
        serde_json::to_value(&display.model_spec).unwrap()["status"],
        json!("unknown")
    );
}

#[test]
fn header_and_footer_display_values_share_the_same_context_string() {
    let route = route(
        ProviderId::Google,
        "gemini-3.5-flash",
        ProviderBackendKind::AntigravityCliAuth,
        None,
    );
    let context = context(&route, Some(1_048_576), ContextConfidence::Known);
    let display = build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            context_metadata: Some(&context),
            ..input(&route, 0.0)
        },
        &clock(),
    );
    assert_eq!(display.context_display, "");
    assert!(display.model_display.contains("Google / Gemini 3.5 Flash"));
    assert!(
        display
            .footer_model_display
            .contains("Google / Gemini 3.5 Flash")
    );
}

#[test]
fn provider_label_system_recognizes_mistral_vibe_cli() {
    let route = route(
        ProviderId::Mistral,
        "mistral-medium-3.5",
        ProviderBackendKind::MistralVibeCliAuth,
        None,
    );
    let context = context(&route, None, ContextConfidence::Known);
    let display = build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            context_metadata: Some(&context),
            ..input(&route, 0.0)
        },
        &clock(),
    );
    assert_eq!(display.provider_label, "Mistral Vibe CLI");
    assert_eq!(
        display.footer_model_display,
        "Mistral Vibe CLI / mistral-medium-3.5"
    );
}

#[test]
fn local_route_omits_the_non_adjustable_reasoning_suffix() {
    let route = route(
        ProviderId::Local,
        "qwen/qwen3.8-27b",
        ProviderBackendKind::LocalOpenaiCompatible,
        None,
    );
    let context = context(&route, None, ContextConfidence::Known);
    let display = build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            context_metadata: Some(&context),
            ..input(&route, 0.0)
        },
        &clock(),
    );
    assert_eq!(display.model_display, "Local / qwen/qwen3.8-27b · Agent");
    assert_eq!(
        display.footer_model_display,
        "Local / qwen/qwen3.8-27b · Agent"
    );
    assert!(!display.footer_model_display.contains("(Low)"));
}

#[test]
fn codexa_native_does_not_silently_relabel_unavailable_legacy_routes() {
    let route = route(
        ProviderId::CodexaNative,
        "codexa-900m-sft-v2-native",
        ProviderBackendKind::CodexaNativePytorch,
        None,
    );
    let context = context(&route, None, ContextConfidence::Known);
    let display = build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            context_metadata: Some(&context),
            ..input(&route, 0.0)
        },
        &clock(),
    );
    assert_eq!(
        display.footer_model_display,
        "Codexa Native / codexa-900m-sft-v2-native"
    );
}

#[test]
fn codexa_cupy_is_presented_as_a_codexa_native_model_route() {
    let route = route(
        ProviderId::CodexaCupy,
        "codexa-250m-cupy",
        ProviderBackendKind::CodexaCupy,
        None,
    );
    let context = context(&route, None, ContextConfidence::Known);
    let display = build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            context_metadata: Some(&context),
            ..input(&route, 0.0)
        },
        &clock(),
    );
    assert_eq!(display.provider_label, "Codexa Native");
    assert_eq!(
        display.footer_model_display,
        "Codexa Native / codexa-250m-cupy"
    );
}

#[test]
fn a_level_in_the_models_name_is_not_shown_twice() {
    let mut model = capability("gemini-3.8-flash-medium", "Gemini 3.8 Flash (Medium)");
    model.default_reasoning_level = Some("medium".to_string());
    let route = route(
        ProviderId::Google,
        &model.model,
        ProviderBackendKind::AntigravityCliAuth,
        None,
    );
    let display = build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            model_capability: Some(&model),
            ..input(&route, 0.0)
        },
        &clock(),
    );
    assert_eq!(
        display.footer_model_display,
        "Google / Gemini 3.8 Flash (Medium)"
    );
}

// ---- Ubume's own rule for the level ----

#[test]
fn the_level_that_is_sent_is_shown_or_else_the_default_the_provider_names() {
    let described = |default: Option<&str>| CodexModelCapability {
        default_reasoning_level: default.map(str::to_string),
        ..capability("m", "M")
    };
    for (provider, name) in [
        (ProviderId::Openai, "OpenAI Codex CLI"),
        (ProviderId::Anthropic, "Claude Code CLI"),
        (ProviderId::Mistral, "Mistral Vibe CLI"),
    ] {
        for (sent, model, shown) in [
            (Some("high"), Some(described(Some("medium"))), "M (High)"),
            // The app decides what is sent. Nothing is corrected here.
            (Some("max"), Some(described(Some("medium"))), "M (Max)"),
            (Some("high"), None, "m (High)"),
            (None, Some(described(Some("medium"))), "M (Medium)"),
            (Some(""), Some(described(Some("medium"))), "M (Medium)"),
            (None, Some(described(None)), "M"),
            (None, None, "m"),
        ] {
            let route = route(provider, "m", ProviderBackendKind::CodexCliAuth, sent);
            let display = build_active_runtime_display(
                &ActiveRuntimeDisplayInput {
                    model_capability: model.as_ref(),
                    ..input(&route, 0.0)
                },
                &clock(),
            );
            assert_eq!(display.model_only_display, shown, "{provider:?} {sent:?}");
            assert_eq!(display.footer_model_display, format!("{name} / {shown}"));
        }
    }
}
