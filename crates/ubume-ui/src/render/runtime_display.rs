//! Labels for the active provider, model, reasoning level and context use, shown in the header
//! and below the composer, and the look of the permission-mode indicator.
//!
//! Pure functions over the route, the model's capability record and its context metadata; no
//! state or caching. [`build_active_runtime_display`] feeds the header and the composer
//! (through [`runtime_display_to_summary`]); [`get_mode_display_spec`] feeds the composer's
//! mode indicator.

use ubume_core::clock::Clock;
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::config::settings::{format_mode_label, format_reasoning_label};
use ubume_core::models::codex_model_capabilities::CodexModelCapability;
use ubume_core::models::reasoning_control::{is_supported_reasoning, reconcile_reasoning};
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId, ProviderInteractionMode};
use ubume_core::provider_runtime::antigravity::antigravity_model_label;
use ubume_core::provider_runtime::codexa_native_config::codexa_model_label;
use ubume_core::provider_runtime::context_metadata::{
    ContextConfidence, ContextLengthSource, ModelContextMetadata, ModelSpec,
    context_metadata_to_model_spec, format_context_compact,
};
use ubume_core::provider_runtime::local_interaction::local_interaction_mode;
use ubume_core::provider_runtime::types::{ActiveProviderRoute, ProviderModel, ReasoningControl};
use ubume_json::{Tri, Value};
use ubume_text::js;

use crate::theme::{Theme, ThemeToken};

/// What the runtime labels are built from.
#[derive(Debug, Clone, Copy)]
pub struct ActiveRuntimeDisplayInput<'a> {
    /// The provider and model requests go to.
    pub route: &'a ActiveProviderRoute,
    /// The global reasoning level, used when the route names none.
    pub reasoning_level: &'a str,
    /// The permission mode id.
    pub mode: &'a str,
    /// Tokens used in the conversation so far.
    pub tokens_used: f64,
    /// The model's capability record, when the catalog has one.
    pub model_capability: Option<&'a CodexModelCapability>,
    /// Context metadata, trusted only when it is for this route's provider and model.
    pub context_metadata: Option<&'a ModelContextMetadata>,
    /// Whether the route runs on a local server; only then is context use shown.
    pub is_local_runtime: bool,
    /// Identifies the local server; metadata read from another server is ignored.
    pub connection_key: Option<&'a str>,
    /// The configured interaction mode of a local route.
    pub local_interaction: Option<ProviderInteractionMode>,
    /// The Antigravity models the app currently knows (discovered this session, or else read
    /// from the model cache), used to name a Google model that has no capability label.
    pub antigravity_models: &'a [ProviderModel],
}

/// The labels built for the active runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveRuntimeDisplay {
    /// `OpenAI Codex CLI`, `Local · LM Studio`, …
    pub provider_label: String,
    /// `provider / model / reasoning: level`, or `provider / model` (with ` · Chat` or
    /// ` · Agent` on local routes).
    pub model_display: String,
    /// `model (level)`, or the model alone.
    pub model_only_display: String,
    /// `provider / model (level)`, or the same as [`ActiveRuntimeDisplay::model_display`]
    /// without reasoning.
    pub footer_model_display: String,
    /// `used / limit` on local runtimes (`Unknown` without a trusted limit); empty otherwise.
    pub context_display: String,
    /// Whether the context label is shown at all (local runtimes only).
    pub show_context: bool,
    /// The permission mode's label.
    pub mode_label: String,
    /// The composer's model spec for the trusted context metadata.
    pub model_spec: ModelSpec,
}

/// The display name of a provider id.
fn provider_display(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Openai => "OpenAI Codex CLI",
        ProviderId::Anthropic => "Claude Code CLI",
        ProviderId::Google => "Google",
        ProviderId::Mistral => "Mistral Vibe CLI",
        ProviderId::Local => "Local",
        ProviderId::CodexaNative | ProviderId::CodexaCupy => "Codexa Native",
    }
}

/// A context window: whole millions (and the 2^20 window) as `1M`, other millions to one
/// decimal, smaller limits in the compact form.
fn format_context_limit(value: f64) -> String {
    if value >= 1_000_000.0 {
        let millions = value / 1_000_000.0;
        return if millions.fract() == 0.0 || (millions - 1.048576).abs() < 0.000001 {
            format!("{}M", js::number_to_string(js::round(millions)))
        } else {
            format!("{}M", js::to_fixed(millions, 1))
        };
    }
    format_context_compact(value)
}

/// Used tokens in the compact form, with a capital `K` for thousands.
fn format_used_tokens(value: f64) -> String {
    let compact = format_context_compact(value);
    match compact.strip_suffix('k') {
        Some(stem) => format!("{stem}K"),
        None => compact,
    }
}

/// The metadata when it is for the route's provider and model (and, given a connection
/// key, read from that server).
fn context_for_route<'a>(
    metadata: Option<&'a ModelContextMetadata>,
    route: &ActiveProviderRoute,
    connection_key: Option<&str>,
) -> Option<&'a ModelContextMetadata> {
    metadata.filter(|metadata| {
        metadata.provider_id == route.provider_id
            && metadata.model_id == route.model_id
            && connection_key
                .is_none_or(|key| key.is_empty() || metadata.connection_key.as_deref() == Some(key))
    })
}

fn get_model_label(
    route: &ActiveProviderRoute,
    capability: Option<&CodexModelCapability>,
    antigravity_models: &[ProviderModel],
) -> String {
    if route.provider_id == ProviderId::Local {
        return route.model_id.clone();
    }
    if let Some(capability) = capability.filter(|capability| !capability.label.is_empty()) {
        return capability.label.clone();
    }
    match route.provider_id {
        ProviderId::Google => antigravity_model_label(&route.model_id, antigravity_models),
        // An empty capability label is kept: only a missing record falls back to the id.
        ProviderId::Anthropic => {
            capability.map_or_else(|| route.model_id.clone(), |found| found.label.clone())
        }
        // Keeps variant identity and leaves unsupported legacy ids visibly unchanged.
        ProviderId::CodexaNative => codexa_model_label(&route.model_id),
        _ => route.model_id.clone(),
    }
}

/// `raw.capabilities.tools` of the model's own record, when it is a boolean.
fn raw_supports_tools(capability: Option<&CodexModelCapability>) -> Option<bool> {
    capability?
        .raw
        .get("capabilities")?
        .get("tools")
        .and_then(Value::as_bool)
}

/// Builds the provider, model, reasoning and context labels for the active route.
///
/// The reasoning shown is the effective level: reconciled through the model's reasoning
/// control when it has one, otherwise the requested level only if the model supports it
/// (else its default); without capability data only OpenAI routes show the requested level.
/// Claude routes show the requested level, marked `unavailable` when the model does not
/// support it. The level is left out when the model label already ends with `(level)`.
/// Context use is shown only for local runtimes, and only trusted when the metadata matches
/// the current provider and model. `clock` stamps the model spec.
pub fn build_active_runtime_display(
    input: &ActiveRuntimeDisplayInput<'_>,
    clock: &dyn Clock,
) -> ActiveRuntimeDisplay {
    let route = input.route;
    let capability = input.model_capability;
    let provider_label = match (route.provider_id, route.local_backend) {
        (ProviderId::Local, Some(backend)) => format!(
            "Local · {}",
            if backend == LocalBackendId::Unsloth {
                "Unsloth"
            } else {
                "LM Studio"
            }
        ),
        _ => provider_display(route.provider_id).to_string(),
    };
    let raw_reasoning: &str = match &route.reasoning {
        Some(reasoning) => reasoning,
        None if matches!(
            route.provider_id,
            ProviderId::Google | ProviderId::Anthropic
        ) =>
        {
            ""
        }
        None => input.reasoning_level,
    };
    let control = capability.and_then(|capability| capability.reasoning_control.as_ref());
    let supported = capability.is_some_and(|capability| {
        capability
            .supported_reasoning_levels
            .as_ref()
            .is_some_and(|levels| levels.iter().any(|level| level.id == raw_reasoning))
            || matches!(
                capability.reasoning_control,
                Some(ReasoningControl::Budget { .. })
            )
    });
    let effective_reasoning: Option<String> = if control.is_some() {
        Some(reconcile_reasoning(control, raw_reasoning))
    } else if supported {
        Some(raw_reasoning.to_string())
    } else {
        capability.and_then(|capability| capability.default_reasoning_level.clone())
    };
    let claude_supported = if control.is_some() {
        is_supported_reasoning(control, raw_reasoning)
    } else {
        supported
    };
    // Local runtimes own their reasoning behaviour, so a level is shown only where the model
    // or the provider gives one; the global fallback is never presented as a local setting.
    let reasoning: Option<String> = if route.provider_id == ProviderId::Anthropic {
        (!raw_reasoning.is_empty()).then(|| {
            format!(
                "{}{}",
                format_reasoning_label(raw_reasoning),
                if claude_supported { "" } else { " unavailable" }
            )
        })
    } else if let Some(effective) = effective_reasoning.filter(|level| !level.is_empty()) {
        Some(format_reasoning_label(&effective))
    } else if capability.is_none()
        && route.provider_id == ProviderId::Openai
        && !raw_reasoning.is_empty()
    {
        Some(format_reasoning_label(raw_reasoning))
    } else {
        None
    }
    .filter(|label| !label.is_empty());
    let model_label = get_model_label(route, capability, input.antigravity_models);
    let local_mode = if route.provider_id == ProviderId::Local {
        let mode = local_interaction_mode(input.local_interaction, raw_supports_tools(capability));
        format!(
            " · {}",
            if mode == ProviderInteractionMode::Chat {
                "Chat"
            } else {
                "Agent"
            }
        )
    } else {
        String::new()
    };
    let shown_reasoning = reasoning
        .as_deref()
        .filter(|reasoning| !model_label.ends_with(&format!("({reasoning})")));
    let valid_context_metadata =
        context_for_route(input.context_metadata, route, input.connection_key);
    let context_display = match valid_context_metadata
        .and_then(|metadata| metadata.context_length.map(|length| (metadata, length)))
    {
        Some((metadata, length)) => format!(
            "{} / {}{}",
            format_used_tokens(input.tokens_used),
            if metadata.confidence == ContextConfidence::Estimated {
                "~"
            } else {
                ""
            },
            format_context_limit(length as f64)
        ),
        None => "Unknown".to_string(),
    };
    let model_spec = match valid_context_metadata {
        Some(metadata) => context_metadata_to_model_spec(metadata, clock),
        None => context_metadata_to_model_spec(
            &ModelContextMetadata {
                provider_id: route.provider_id,
                model_id: route.model_id.clone(),
                connection_key: None,
                context_length: None,
                source: ContextLengthSource::Unknown,
                confidence: ContextConfidence::Unknown,
                raw: Tri::Absent,
                raw_field: None,
                error: Some("Context length unavailable for this model.".to_string()),
            },
            clock,
        ),
    };

    let (model_only_display, model_display, footer_model_display) = match shown_reasoning {
        Some(reasoning) => (
            format!("{model_label} ({reasoning})"),
            format!("{provider_label} / {model_label} / reasoning: {reasoning}"),
            format!("{provider_label} / {model_label} ({reasoning})"),
        ),
        None => (
            model_label.clone(),
            format!("{provider_label} / {model_label}{local_mode}"),
            format!("{provider_label} / {model_label}{local_mode}"),
        ),
    };
    ActiveRuntimeDisplay {
        provider_label,
        model_display,
        model_only_display,
        footer_model_display,
        context_display: if input.is_local_runtime {
            context_display
        } else {
            String::new()
        },
        show_context: input.is_local_runtime,
        mode_label: if route.provider_id == ProviderId::CodexaNative {
            "Chat · no tools".to_string()
        } else {
            format_mode_label(input.mode)
        },
        model_spec,
    }
}

/// `base` with the display's provider, model and context labels laid over it.
pub fn runtime_display_to_summary(
    display: &ActiveRuntimeDisplay,
    base: &RuntimeSummary,
) -> RuntimeSummary {
    RuntimeSummary {
        provider_label: display.provider_label.clone(),
        model_label: Some(display.model_display.clone()),
        context_label: Some(display.context_display.clone()),
        ..base.clone()
    }
}

/// The glyph, colors and weights of the permission-mode indicator. Colors are the theme's
/// configured strings; `None` where a custom theme left a token without text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeDisplaySpec {
    /// The mode's label.
    pub label: String,
    /// `◉` full access, `◎` auto, `○` read-only.
    pub ring_glyph: &'static str,
    /// The ring's color.
    pub ring_color: Option<String>,
    /// The color behind the ring.
    pub ring_fill: Option<String>,
    /// The icon's color.
    pub icon_color: Option<String>,
    /// The label's color.
    pub label_color: Option<String>,
    /// Whether the label is bold.
    pub label_bold: bool,
    /// Whether the ring is bold.
    pub ring_bold: bool,
}

/// The permission-mode indicator for `mode`; an unknown mode looks like read-only
/// (`suggest`) but keeps its own label.
pub fn get_mode_display_spec(mode: &str, theme: &Theme) -> ModeDisplaySpec {
    let color = |token| theme.raw(token).map(str::to_string);
    let label = format_mode_label(mode);
    match mode {
        "full-auto" => ModeDisplaySpec {
            label,
            ring_glyph: "◉",
            ring_color: color(ThemeToken::Warning),
            ring_fill: color(ThemeToken::Border),
            icon_color: color(ThemeToken::Warning),
            label_color: color(ThemeToken::Text),
            label_bold: true,
            ring_bold: true,
        },
        "auto-edit" => ModeDisplaySpec {
            label,
            ring_glyph: "◎",
            ring_color: color(ThemeToken::BorderFocused),
            ring_fill: color(ThemeToken::SurfaceMuted),
            icon_color: color(ThemeToken::Prompt),
            label_color: color(ThemeToken::Text),
            label_bold: true,
            ring_bold: false,
        },
        _ => ModeDisplaySpec {
            label,
            ring_glyph: "○",
            ring_color: color(ThemeToken::Success),
            ring_fill: color(ThemeToken::SurfaceMuted),
            icon_color: color(ThemeToken::Success),
            label_color: color(ThemeToken::TextMuted),
            label_bold: false,
            ring_bold: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_limits_round_whole_and_binary_millions() {
        assert_eq!(format_context_limit(1_000_000.0), "1M");
        assert_eq!(format_context_limit(1_048_576.0), "1M");
        assert_eq!(format_context_limit(1_500_000.0), "1.5M");
        assert_eq!(format_context_limit(200_000.0), "200K");
        assert_eq!(format_context_limit(8192.0), "8.2k");
        assert_eq!(format_used_tokens(12_400.0), "12.4K");
        assert_eq!(format_used_tokens(512.0), "512");
    }
}
