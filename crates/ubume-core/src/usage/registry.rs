//! Which usage reader serves a route: the one that reads the account the route really uses
//! (Claude Code or the direct Anthropic API, and so on), with the scope its answers are kept
//! under. Adding a provider means adding a case here only.

use std::sync::Arc;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::host::Host;
use crate::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use crate::provider_runtime::anthropic::AnthropicRuntime;
use crate::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use crate::usage::anthropic_api_usage::AnthropicApiUsageAdapter;
use crate::usage::antigravity_usage::AntigravityUsageAdapter;
use crate::usage::claude_code_usage::ClaudeCodeUsageAdapter;
use crate::usage::codex_usage::CodexUsageAdapter;
use crate::usage::local_usage::LocalUsageAdapter;
use crate::usage::local_usage_tracker::LocalUsageTracker;
use crate::usage::mistral_vibe_usage::MistralVibeUsageAdapter;
use crate::usage::normalize::build_usage_scope_key;
use crate::usage::types::{
    ProviderUsageSnapshot, UsageAdapter, UsageBillingMode, UsageFreshness, UsageRequestContext,
    UsageStatus,
};

/// The snapshot for a provider that offers no usage interface, at time `now`.
pub fn build_unsupported_usage_snapshot(
    context: &UsageRequestContext,
    now: Millis,
) -> ProviderUsageSnapshot {
    let provider = context.route.provider_id.id().to_string();
    ProviderUsageSnapshot {
        provider_id: provider.clone(),
        provider_label: provider,
        scope_key: context.scope_key.clone(),
        account: None,
        billing_mode: UsageBillingMode::Unknown,
        status: UsageStatus::Unsupported,
        retrieved_at: Some(now),
        freshness: UsageFreshness::Live,
        source: "none".to_string(),
        limits: Vec::new(),
        facts: Vec::new(),
        message: Some(
            "This provider does not expose a supported usage interface to Ubume.".to_string(),
        ),
        description: None,
        links: None,
    }
}

/// The reader for a provider that offers no usage interface. Passive: it contacts nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedUsageAdapter;

impl UsageAdapter for UnsupportedUsageAdapter {
    fn id(&self) -> &str {
        "unsupported"
    }

    fn passive(&self) -> bool {
        true
    }

    fn fetch(
        &self,
        context: &UsageRequestContext,
        _cancel: &CancelToken,
        clock: &dyn Clock,
    ) -> Result<ProviderUsageSnapshot, String> {
        Ok(build_unsupported_usage_snapshot(context, clock.now_ms()))
    }
}

/// The reader for a route, the route as it will actually run, and the scope its answers are
/// kept under.
#[derive(Clone)]
pub struct UsageTarget {
    /// The reader that serves the route.
    pub adapter: Arc<dyn UsageAdapter>,
    /// The route as it will actually run: for Anthropic, Claude Code or the direct API.
    pub route: ProviderRoute,
    /// The scope the reader's answers are kept under.
    pub scope_key: String,
}

impl std::fmt::Debug for UsageTarget {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UsageTarget")
            .field("adapter", &self.adapter.id())
            .field("route", &self.route)
            .field("scope_key", &self.scope_key)
            .finish()
    }
}

/// One reader per provider, shared by every request. Clones share the readers and what the
/// passive ones read.
#[derive(Clone)]
pub struct UsageRegistry {
    /// Decides whether an Anthropic route runs through Claude Code or the API.
    anthropic: AnthropicRuntime,
    codex: Arc<dyn UsageAdapter>,
    claude_code: Arc<dyn UsageAdapter>,
    anthropic_api: Arc<dyn UsageAdapter>,
    antigravity: Arc<dyn UsageAdapter>,
    mistral_vibe: Arc<dyn UsageAdapter>,
    local: Arc<dyn UsageAdapter>,
}

impl UsageRegistry {
    /// The readers for `host`. Anthropic API usage is read from the rate limits `anthropic`
    /// observes, which also decides how an Anthropic route runs; Local usage is read from
    /// `local_usage`.
    pub fn new(
        host: Host,
        anthropic: AnthropicRuntime,
        local_usage: LocalUsageTracker,
    ) -> UsageRegistry {
        UsageRegistry {
            codex: Arc::new(CodexUsageAdapter::new(host.clone())),
            claude_code: Arc::new(ClaudeCodeUsageAdapter::new(host.clone())),
            anthropic_api: Arc::new(AnthropicApiUsageAdapter::new(
                anthropic.rate_limits().clone(),
            )),
            antigravity: Arc::new(AntigravityUsageAdapter::new(host)),
            mistral_vibe: Arc::new(MistralVibeUsageAdapter),
            local: Arc::new(LocalUsageAdapter::new(local_usage)),
            anthropic,
        }
    }

    /// The reader for the account `route` really uses, with `provider_config` being the
    /// provider's saved settings. An Anthropic route is read through the API reader when it
    /// will run with an API key, and through Claude Code otherwise.
    pub fn resolve_usage_target(
        &self,
        route: &ProviderRoute,
        provider_config: Option<&ProviderWorkspaceOverride>,
    ) -> UsageTarget {
        let mut effective = route.clone();
        let adapter = match route.provider_id {
            ProviderId::Openai => &self.codex,
            ProviderId::Anthropic => {
                let backend_kind = self
                    .anthropic
                    .resolve_anthropic_execution_backend(route.backend_kind, provider_config);
                effective.backend_kind = backend_kind;
                if backend_kind == ProviderBackendKind::AnthropicApiKey {
                    &self.anthropic_api
                } else {
                    &self.claude_code
                }
            }
            ProviderId::Google => &self.antigravity,
            ProviderId::Mistral => &self.mistral_vibe,
            ProviderId::Local | ProviderId::CodexaNative | ProviderId::CodexaCupy => &self.local,
        };
        let scope_key = build_usage_scope_key(&effective, provider_config);
        UsageTarget {
            adapter: Arc::clone(adapter),
            route: effective,
            scope_key,
        }
    }
}
