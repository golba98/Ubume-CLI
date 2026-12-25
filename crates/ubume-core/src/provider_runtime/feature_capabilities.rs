//! Which features each provider adapter declares. A declaration is never a claim that a live
//! check passed.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use super::types::{ProviderBackendKind, ProviderModel, ReasoningControl};
use crate::provider_launcher::types::{ProviderId, ProviderInteractionMode};

crate::string_enum! {
    /// A feature of the provider matrix, in the matrix's order.
    pub enum ProviderFeature {
        ModelDiscovery = "modelDiscovery",
        Connection = "connection",
        Chat = "chat",
        Streaming = "streaming",
        Tools = "tools",
        FileEdits = "fileEdits",
        Commands = "commands",
        Approvals = "approvals",
        PlanMode = "planMode",
        Reasoning = "reasoning",
        Attachments = "attachments",
        Browser = "browser",
        Cancellation = "cancellation",
        Sessions = "sessions",
        Resume = "resume",
        Diffs = "diffs",
        Checkpoints = "checkpoints",
        QueuedPrompts = "queuedPrompts",
        WorkspaceSwitching = "workspaceSwitching",
        ConcurrentTerminals = "concurrentTerminals",
        TerminalLifecycle = "terminalLifecycle",
        Minecraft = "minecraft",
    }
}

/// Every feature of the matrix, in order.
pub const PROVIDER_FEATURES: &[ProviderFeature] = ProviderFeature::ALL;

crate::string_enum! {
    /// Whether a feature can be used.
    pub enum FeatureSupport {
        Available = "available",
        Unavailable = "unavailable",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// What a feature's support was decided from.
    pub enum FeatureSource {
        Adapter = "adapter",
        Model = "model",
        Configuration = "configuration",
    }
}

/// Whether one feature can be used, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureCapability {
    pub support: FeatureSupport,
    pub source: FeatureSource,
    pub reason: String,
}

/// Every feature of the matrix with its support, in [`PROVIDER_FEATURES`] order.
pub type ProviderFeatureCapabilities = IndexMap<ProviderFeature, FeatureCapability>;

fn capability(support: FeatureSupport, source: FeatureSource, reason: &str) -> FeatureCapability {
    FeatureCapability {
        support,
        source,
        reason: reason.to_string(),
    }
}

fn available(reason: &str) -> FeatureCapability {
    capability(FeatureSupport::Available, FeatureSource::Adapter, reason)
}

fn unknown(reason: &str) -> FeatureCapability {
    capability(
        FeatureSupport::Unknown,
        FeatureSource::Configuration,
        reason,
    )
}

fn unavailable(reason: &str) -> FeatureCapability {
    capability(FeatureSupport::Unavailable, FeatureSource::Adapter, reason)
}

const CHAT_ONLY: &str = "This route uses chat-only mode. Configure interaction_mode: agent to use the existing Harness tools and approvals where the model supports them.";

/// What a provider's adapter declares for each feature on `backend`, given the selected
/// model and interaction mode when they are known.
pub fn provider_feature_capabilities(
    provider: ProviderId,
    backend: ProviderBackendKind,
    model: Option<&ProviderModel>,
    interaction_mode: Option<ProviderInteractionMode>,
) -> ProviderFeatureCapabilities {
    use ProviderFeature as F;
    let mut result: ProviderFeatureCapabilities = PROVIDER_FEATURES
        .iter()
        .map(|feature| {
            (
                *feature,
                available(
                    "Implemented by the adapter or shared Ubume lifecycle; live verification is separate.",
                ),
            )
        })
        .collect();
    result.insert(
        F::Browser,
        unknown(
            "Depends on the configured native browser/MCP tools; discovery does not prove execution.",
        ),
    );
    let control = model.and_then(|model| model.reasoning_control.as_ref());
    result.insert(
        F::Reasoning,
        if matches!(control, Some(ReasoningControl::Unsupported)) {
            unavailable("The selected model does not advertise a reasoning control.")
        } else {
            unknown("Only advertised model-specific controls may be sent.")
        },
    );
    if matches!(
        control,
        Some(ReasoningControl::Levels { .. } | ReasoningControl::Budget { .. })
    ) {
        result.insert(
            F::Reasoning,
            capability(
                FeatureSupport::Available,
                FeatureSource::Model,
                "The selected model advertises this control; request success is verified independently.",
            ),
        );
    }
    if provider == ProviderId::Local {
        let mut tools = unknown(
            "Native tools have not yet been verified for this endpoint/model. No model-name assumptions are used.",
        );
        if let Some(supported) = model
            .and_then(|model| model.capabilities.as_ref())
            .and_then(|capabilities| capabilities.tools)
        {
            tools = capability(
                if supported {
                    FeatureSupport::Available
                } else {
                    FeatureSupport::Unavailable
                },
                FeatureSource::Model,
                "Server/model metadata, not an execution result.",
            );
        }
        for feature in [F::Tools, F::FileEdits, F::Commands, F::Minecraft] {
            result.insert(feature, tools.clone());
        }
        result.insert(
            F::Browser,
            unknown(
                "Requires a runnable browser and the current Harness policy; browser discovery alone is insufficient.",
            ),
        );
        result.insert(
            F::Attachments,
            unknown("Text attachments are supported; images require a streaming vision model."),
        );
    }
    if provider == ProviderId::Openai {
        result.insert(
            F::Approvals,
            unavailable(
                "Codex subprocess execution owns its native approval policy; no interactive host-approval protocol is exposed by this adapter.",
            ),
        );
    }
    if provider == ProviderId::Google {
        result.insert(
            F::Approvals,
            unavailable(
                "Antigravity owns native permissions; it exposes no host approval round trip.",
            ),
        );
        result.insert(
            F::Streaming,
            unavailable("The installed AGY adapter buffers native output until completion."),
        );
        result.insert(
            F::Attachments,
            unknown(
                "Text can be included in the prompt; image transport is unavailable in this adapter.",
            ),
        );
    }
    let api_chat = backend == ProviderBackendKind::AnthropicApiKey
        && interaction_mode != Some(ProviderInteractionMode::Agent);
    if api_chat || interaction_mode == Some(ProviderInteractionMode::Chat) {
        for feature in [
            F::Tools,
            F::FileEdits,
            F::Commands,
            F::Approvals,
            F::PlanMode,
            F::Browser,
            F::Minecraft,
        ] {
            result.insert(feature, unavailable(CHAT_ONLY));
        }
    }
    if api_chat {
        result.insert(
            F::Streaming,
            unavailable(
                "The default direct API chat path returns a complete response; opt-in agent mode streams through the Harness.",
            ),
        );
    }
    if matches!(provider, ProviderId::CodexaNative | ProviderId::CodexaCupy) {
        for feature in [
            F::Tools,
            F::FileEdits,
            F::Commands,
            F::Approvals,
            F::PlanMode,
            F::Reasoning,
            F::Attachments,
            F::Browser,
            F::Minecraft,
        ] {
            result.insert(
                feature,
                unavailable("Experimental native model route is explicitly chat-only."),
            );
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_backend_declares_every_matrix_feature_without_claiming_live_verification() {
        for id in ProviderId::ALL {
            let row =
                provider_feature_capabilities(*id, ProviderBackendKind::Unavailable, None, None);
            assert_eq!(
                row.keys().copied().collect::<Vec<_>>(),
                PROVIDER_FEATURES.to_vec()
            );
            assert_eq!(
                row[&ProviderFeature::Chat].support,
                FeatureSupport::Available
            );
        }
    }

    #[test]
    fn model_name_hints_cannot_certify_local_tools_or_native_host_approvals() {
        let support = |provider, backend, mode, feature| {
            provider_feature_capabilities(provider, backend, None, mode)[&feature].clone()
        };
        assert_eq!(
            support(
                ProviderId::Local,
                ProviderBackendKind::LocalOpenaiCompatible,
                None,
                ProviderFeature::Tools
            )
            .support,
            FeatureSupport::Unknown
        );
        assert_eq!(
            support(
                ProviderId::Google,
                ProviderBackendKind::AntigravityCliAuth,
                None,
                ProviderFeature::Approvals
            )
            .support,
            FeatureSupport::Unavailable
        );
        assert!(
            support(
                ProviderId::Anthropic,
                ProviderBackendKind::AnthropicApiKey,
                None,
                ProviderFeature::Tools
            )
            .reason
            .contains("interaction_mode: agent")
        );
        assert_eq!(
            support(
                ProviderId::CodexaNative,
                ProviderBackendKind::CodexaNativePytorch,
                None,
                ProviderFeature::Commands
            )
            .support,
            FeatureSupport::Unavailable
        );
        assert_eq!(
            support(
                ProviderId::Google,
                ProviderBackendKind::AntigravityCliAuth,
                None,
                ProviderFeature::Streaming
            )
            .support,
            FeatureSupport::Unavailable
        );
        assert_eq!(
            support(
                ProviderId::Anthropic,
                ProviderBackendKind::AnthropicApiKey,
                Some(ProviderInteractionMode::Agent),
                ProviderFeature::Tools
            )
            .support,
            FeatureSupport::Available
        );
    }
}
