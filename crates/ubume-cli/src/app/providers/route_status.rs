//! Port of `src/app/providers/routeStatus.ts`: the `/status` route report, which provider is
//! the workspace default, which route chats use, its context window, and every provider's
//! routing state with its diagnostics.

use indexmap::IndexMap;
use ubume_core::provider_launcher::types::{ProviderConfig, ProviderId};
use ubume_core::provider_runtime::context_metadata::{
    ContextConfidence, ContextLengthSource, ModelContextMetadata, format_context_compact,
};
use ubume_core::provider_runtime::types::{Diagnostics, ProviderBackendKind, ProviderRoute};

use crate::app::App;
use crate::commands::diagnostics_format::format_provider_route_diagnostics;

/// What a provider's runtime says about itself, which the report shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderRouteFacts {
    /// Whether the runtime can send chats at all.
    pub route_available: bool,
    /// Whether the provider is routable in this channel and reports itself set up.
    pub route_configured: bool,
    /// The kind of backend its model discovery reports.
    pub backend_kind: ProviderBackendKind,
}

/// What [`format_route_status`] reports on.
#[derive(Debug, Clone, Copy)]
pub struct RouteStatusInput<'a> {
    pub provider_registry: &'a [ProviderConfig],
    pub diagnostics: &'a IndexMap<String, Diagnostics>,
    pub active_provider_route: &'a ProviderRoute,
    pub active_context_metadata: Option<&'a ModelContextMetadata>,
    pub workspace_default_provider: Option<&'a ProviderConfig>,
    pub active_route_provider: Option<&'a ProviderConfig>,
    /// Whether the active route's runtime can send chats.
    pub active_route_available: bool,
}

/// Whether Ubume itself can send chats to a provider.
fn routing_status(route_available: bool, route_configured: bool) -> &'static str {
    if !route_available {
        "unavailable"
    } else if route_configured {
        "configured"
    } else {
        "not configured"
    }
}

/// The active context window with its source, e.g. "~128K (registry)" or "Unknown".
fn format_context_line(metadata: Option<&ModelContextMetadata>) -> String {
    let value = match metadata.and_then(|metadata| metadata.context_length.map(|n| (metadata, n))) {
        Some((metadata, length)) => format!(
            "{}{}",
            if metadata.confidence == ContextConfidence::Estimated {
                "~"
            } else {
                ""
            },
            format_context_compact(length as f64)
        ),
        None => "Unknown".to_string(),
    };
    let source = match metadata {
        Some(metadata) if metadata.source != ContextLengthSource::Unknown => {
            format!(" ({})", metadata.source.id())
        }
        _ => String::new(),
    };
    format!("{value}{source}")
}

/// Builds the full route status report. `facts` says what each provider's runtime reports.
pub fn format_route_status(
    input: &RouteStatusInput<'_>,
    facts: &dyn Fn(ProviderId) -> ProviderRouteFacts,
) -> String {
    let route = input.active_provider_route;
    let provider_lines = input.provider_registry.iter().map(|provider| {
        let runtime = facts(provider.id);
        let status = routing_status(runtime.route_available, runtime.route_configured);
        format_provider_route_diagnostics(
            &format!(
                "  {} routing: {status} ({})",
                provider.display_name,
                runtime.backend_kind.id()
            ),
            provider.id.id(),
            input.diagnostics.get(provider.id.id()),
        )
    });
    fn name(provider: Option<&ProviderConfig>) -> &str {
        provider.map_or("OpenAI", |provider| provider.display_name.as_str())
    }
    let launch = input
        .active_route_provider
        .is_some_and(|provider| provider.launch_command.is_some());
    [
        "Route status:".to_string(),
        format!(
            "  Workspace default provider: {}",
            name(input.workspace_default_provider)
        ),
        format!(
            "  Active chat route: {} / {}",
            name(input.active_route_provider),
            route.model_id
        ),
        format!(
            "  Context: {}",
            format_context_line(input.active_context_metadata)
        ),
        format!("  Backend kind: {}", route.backend_kind.id()),
        format!(
            "  In-Ubume routing: {}",
            routing_status(
                input.active_route_available,
                facts(route.provider_id).route_configured
            )
        ),
        format!(
            "  External launch: {}",
            if launch { "Available" } else { "Unavailable" }
        ),
    ]
    .into_iter()
    .chain(provider_lines)
    .collect::<Vec<_>>()
    .join("\n")
}

/// What the provider runtimes of the application say, read now.
pub fn runtime_facts(app: &App, provider: ProviderId) -> ProviderRouteFacts {
    let registry = &app.services.registry;
    let runtime = registry.get_provider_runtime(provider);
    ProviderRouteFacts {
        route_available: runtime.route_available(),
        route_configured: registry.is_provider_route_configured(provider, &app.services.host.env),
        backend_kind: runtime.discover_models().backend_kind,
    }
}

/// What the cached report was made for: the reference's dependency list. Diagnostics are not
/// in it, as they are in the reference: they live in a ref there, and the registry (rebuilt
/// when the nonce moves) stands for them.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteStatusDependencies {
    context_metadata: u64,
    route: ProviderRoute,
    route_available: bool,
    route_models: (String, u64, u64),
    registry: (String, u64, u64),
    reasoning_level: String,
}

/// The report for the state as drawn. It is made again only when something it depends on
/// changed, as the reference's memo does: diagnostics changed without the registry being
/// rebuilt do not show until it is.
pub fn route_status_message(app: &App) -> String {
    let route = &app.derived.active_route;
    let route_available = app
        .services
        .registry
        .get_provider_runtime(route.provider_id)
        .route_available();
    let dependencies = RouteStatusDependencies {
        context_metadata: app.state.active_context_metadata.version(),
        route: route.clone(),
        route_available,
        route_models: (
            app.derived.route_models.connection.clone(),
            app.state.registry_nonce.version(),
            app.state.model_capabilities.version(),
        ),
        registry: (
            app.derived.runtime().model.clone(),
            app.state.provider_workspace_config.version(),
            app.state.registry_nonce.version(),
        ),
        reasoning_level: app.derived.runtime().reasoning_level.clone(),
    };
    app.hooks
        .active_provider_route
        .route_status
        .borrow_mut()
        .get(dependencies, || {
            format_route_status(
                &RouteStatusInput {
                    provider_registry: &app.derived.providers,
                    diagnostics: &app.state.provider_diagnostics,
                    active_provider_route: route,
                    active_context_metadata: app.state.active_context_metadata.get().as_ref(),
                    workspace_default_provider: app.derived.default_provider(),
                    active_route_provider: app.derived.active_provider(),
                    active_route_available: route_available,
                },
                &|provider| runtime_facts(app, provider),
            )
        })
        .clone()
}
