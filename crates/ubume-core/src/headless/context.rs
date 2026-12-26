//! Resolves which provider, model and runtime a headless command runs with.
//!
//! This is the headless counterpart of the interactive app's provider and model selection. It
//! reads the same saved state: the layered TOML configuration, `providers.json` and the saved
//! conversation. It adds the command line on top. Sessions move between the interactive app
//! and headless runs, so changes of precedence are compatibility changes.
//!
//! Provider selection precedence: `--provider`, the resumed session's provider, the
//! workspace's active route, the workspace default, `openai`.
//!
//! `providers.json` is always opened read-only: a headless run never rewrites the workspace's
//! provider selection.

use std::sync::{Arc, Mutex, PoisonError};

use ubume_text::js;

use crate::config::launch_args::LaunchArgs;
use crate::config::layered_config::{
    LayeredConfigResult, ResolveLayeredConfigOptions, resolve_layered_config,
};
use crate::config::runtime_config::{merge_runtime_config, resolve_runtime_config};
use crate::config::runtime_types::{PartialRuntimeConfig, ResolvedRuntimeConfig};
use crate::executables::executable_resolver::find_executable;
use crate::headless::command_result::{CommandError, CommandFailure, exit_code};
use crate::headless::diagnostics::provider_executable;
use crate::process::process_validation::RealFiles;
use crate::provider_launcher::provider_identity::{
    LEGACY_GOOGLE_MESSAGE, resolve_provider_identity,
};
use crate::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceConfig};
use crate::provider_launcher::workspace_config::load_provider_workspace_config;
use crate::provider_runtime::registry::{ProviderRegistry, effective_provider_runtime};
use crate::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use crate::providers::types::BackendProvider;
use crate::session::conversation::{ResumeRouteMetadata, build_resumed_provider_route};
use crate::workspace::conversation_store::{
    ConversationRecord, LocalHarnessSessionMetadata, NativeSessionReference,
};

/// The saved conversation's sessions that the routed provider reads when a run starts. The
/// saved-run layer updates them while the run streams, so the provider always sees the latest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SavedProviderSessions {
    /// The local harness session to continue.
    pub local_harness_session: Option<LocalHarnessSessionMetadata>,
    /// The native sessions of other tools the conversation can continue in.
    pub native_sessions: Option<Vec<NativeSessionReference>>,
}

/// Everything a headless run needs, resolved once and shared by the saved-run and runner layers.
pub struct HeadlessExecutionContext {
    /// The layered configuration and where it came from.
    pub layered: LayeredConfigResult,
    /// A read-only snapshot of the workspace's `providers.json`.
    pub config: ProviderWorkspaceConfig,
    /// The route the run takes.
    pub route: ProviderRoute,
    /// The runtime configuration with the route's model and reasoning and the provider's
    /// overrides applied; plan mode is off.
    pub runtime: ResolvedRuntimeConfig,
    /// The backend wrapped for the route; reads session metadata lazily from the shared state.
    pub provider: Arc<dyn BackendProvider>,
    /// The sessions the provider reads when a run starts.
    pub saved_sessions: Arc<Mutex<SavedProviderSessions>>,
}

impl std::fmt::Debug for HeadlessExecutionContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HeadlessExecutionContext")
            .field("route", &self.route)
            .finish_non_exhaustive()
    }
}

/// What route resolution is given besides the workspace and the command line.
#[derive(Debug, Clone, Default)]
pub struct ResolveExecutionContextOptions<'a> {
    /// An explicit `--provider`, which overrides the saved route and the Google migration
    /// guard.
    pub provider_id: Option<String>,
    /// The conversation being resumed, if any.
    pub saved: Option<&'a ConversationRecord>,
    /// Inspection mode, used by `status`, `config`, `doctor` and `models`: resolve the route
    /// but skip every execution-readiness check, so a broken setup can still be inspected.
    pub inspect: bool,
}

fn is_saved_provider_resolvable(saved: &ConversationRecord) -> bool {
    resolve_provider_identity(
        saved.metadata.provider_id.as_deref(),
        saved.metadata.backend_kind.as_deref(),
        false,
    )
    .is_some()
}

/// Picks the provider id, following the precedence in the module header. The result may be
/// unknown (an id from a newer version); the caller validates it.
fn select_provider_id(
    config: &ProviderWorkspaceConfig,
    options: &ResolveExecutionContextOptions<'_>,
) -> String {
    let explicit = options
        .provider_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .and_then(|id| resolve_provider_identity(Some(id), None, true));
    let saved = options.saved.and_then(|saved| {
        resolve_provider_identity(
            saved.metadata.provider_id.as_deref(),
            saved.metadata.backend_kind.as_deref(),
            false,
        )
    });
    explicit
        .or(saved)
        .or_else(|| {
            config
                .active_route
                .as_ref()
                .map(|route| route.provider_id.id().to_string())
        })
        .or_else(|| {
            config
                .workspace_default_provider_id
                .map(|id| id.id().to_string())
        })
        .unwrap_or_else(|| "openai".to_string())
}

/// Whether `item` is `key`, optional whitespace and `=`, as the pattern `^key\s*=` reads.
fn is_assignment_to(item: &str, key: &str) -> bool {
    item.strip_prefix(key)
        .is_some_and(|rest| rest.trim_start_matches(js::is_whitespace).starts_with('='))
}

/// Builds the route (provider, model, backend, reasoning, local server).
///
/// Model precedence: an explicit `--model` or `-c model=…`, the saved route, the workspace
/// route, the provider's `currentModel`, the provider default. Reasoning follows the same
/// chain, with `-c model_reasoning_effort=…` first. Google takes no reasoning default, and an
/// explicit Google model clears inherited reasoning, because its models carry their own
/// effort. Claude uses provider-managed effort when no Claude preference was selected.
fn build_provider_route(
    registry: &ProviderRegistry,
    selected: ProviderId,
    base: &ResolvedRuntimeConfig,
    config: &ProviderWorkspaceConfig,
    launch_args: &LaunchArgs,
    saved_route: Option<&ProviderRoute>,
    fallback_backend_kind: ProviderBackendKind,
) -> ProviderRoute {
    let workspace_route = config
        .active_route
        .as_ref()
        .filter(|route| route.provider_id == selected);
    let provider_override = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&selected));
    let model_explicit = launch_args.model_override.is_some()
        || launch_args
            .config_overrides
            .iter()
            .any(|item| is_assignment_to(item, "model"));
    let reasoning_explicit = launch_args
        .config_overrides
        .iter()
        .any(|item| is_assignment_to(item, "model_reasoning_effort"));
    let is_google = selected == ProviderId::Google;

    let model_id = if model_explicit {
        base.model.clone()
    } else {
        saved_route
            .map(|route| route.model_id.clone())
            .or_else(|| workspace_route.map(|route| route.model_id.clone()))
            .or_else(|| provider_override.and_then(|provider| provider.current_model.clone()))
            .unwrap_or_else(|| registry.get_default_route_model(selected, &base.model))
    };

    let reasoning = if reasoning_explicit {
        Some(base.reasoning_level.clone())
    } else if model_explicit && is_google {
        None
    } else {
        saved_route
            .and_then(|route| route.reasoning.clone())
            .or_else(|| workspace_route.and_then(|route| route.reasoning.clone()))
            .or_else(|| provider_override.and_then(|provider| provider.current_reasoning.clone()))
            .or_else(|| {
                (!(is_google || selected == ProviderId::Anthropic))
                    .then(|| base.reasoning_level.clone())
            })
    };

    let local_backend = (selected == ProviderId::Local).then(|| {
        saved_route
            .and_then(|route| route.local_backend)
            .or_else(|| workspace_route.and_then(|route| route.local_backend))
            .or_else(|| provider_override.and_then(|provider| provider.local_backend))
            .unwrap_or(LocalBackendId::LmStudio)
    });

    ProviderRoute {
        provider_id: selected,
        model_id,
        backend_kind: saved_route.map_or(fallback_backend_kind, |route| route.backend_kind),
        reasoning,
        local_backend,
    }
}

/// Fails fast if the provider tool is missing, so the user sees an actionable message instead
/// of a spawn error mid-run. An Anthropic route that will run through the Messages API (a
/// configured key or `ANTHROPIC_API_KEY`) needs no Claude executable; readiness follows the
/// same choice of transport as the run.
fn assert_executable_available(
    registry: &ProviderRegistry,
    selected: ProviderId,
    route: &ProviderRoute,
    runtime: &ResolvedRuntimeConfig,
    config: &ProviderWorkspaceConfig,
    workspace_root: &str,
    label: &str,
) -> Result<(), CommandFailure> {
    let host = registry.host();
    let command = if selected == ProviderId::Openai {
        runtime
            .codex_command_path
            .clone()
            .or_else(|| provider_executable(selected, config, &host.env))
    } else {
        provider_executable(selected, config, &host.env)
    };
    let Some(command) = command.filter(|command| !command.is_empty()) else {
        return Ok(());
    };
    if find_executable(&command, workspace_root, host, &RealFiles).is_some() {
        return Ok(());
    }
    if selected == ProviderId::Anthropic {
        let override_config = config
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&ProviderId::Anthropic));
        if registry
            .anthropic()
            .resolve_anthropic_execution_backend(route.backend_kind, override_config)
            == ProviderBackendKind::AnthropicApiKey
        {
            return Ok(());
        }
    }
    Err(CommandError::new(format!(
        "{label} executable is unavailable: {command}. Install it or configure its explicit path."
    ))
    .into())
}

/// Resolves the provider route and runtime for a headless command. This writes nothing, and
/// only spawns or contacts something if a provider's model discovery does.
///
/// Execution-readiness checks run in a fixed order (skipped in inspect mode), so the first
/// problem the user must fix is the one reported:
/// 1. a legacy Google selection that needs migration (`MIGRATION_REQUIRED`, exit 3);
/// 2. an unknown provider;
/// 3. a saved provider that no longer resolves;
/// 4. a provider that is not routable, cannot run, or is disabled;
/// 5. an older Local chat with no recorded backend;
/// 6. a missing provider executable.
///
/// Checks 2 and 3 also apply in inspect mode.
///
/// # Errors
/// A [`CommandError`] with exit code 3 for every condition above.
pub fn resolve_execution_context(
    registry: &ProviderRegistry,
    workspace_root: &str,
    launch_args: &LaunchArgs,
    options: ResolveExecutionContextOptions<'_>,
) -> Result<HeadlessExecutionContext, CommandFailure> {
    let host = registry.host();
    let saved = options.saved;
    let inspect = options.inspect;
    let explicit_provider = options
        .provider_id
        .as_deref()
        .is_some_and(|id| !id.is_empty());
    let layered = resolve_layered_config(
        host,
        ResolveLayeredConfigOptions {
            workspace_root,
            launch_args,
        },
    );
    let config = load_provider_workspace_config(host, workspace_root, true);
    // Headless runs cannot stop for plan review, so plan mode is always off.
    let base = resolve_runtime_config(
        &merge_runtime_config(
            &layered.runtime,
            &PartialRuntimeConfig {
                plan_mode: Some(false),
                ..PartialRuntimeConfig::default()
            },
            host.platform,
        ),
        host.platform,
    );

    let legacy_google_selection = config.google_migration_required == Some(true)
        || saved.is_some_and(|saved| {
            saved.metadata.provider_id.as_deref() == Some("google")
                && !is_saved_provider_resolvable(saved)
        });
    if !inspect && !explicit_provider && legacy_google_selection {
        return Err(CommandError::with_code(
            LEGACY_GOOGLE_MESSAGE,
            exit_code::UNAVAILABLE,
            "MIGRATION_REQUIRED",
        )
        .into());
    }

    let selected_name = select_provider_id(&config, &options);
    let Some(selected) = ProviderId::from_id(&selected_name) else {
        return Err(CommandError::new(format!(
            "Unknown saved or selected provider: {selected_name}. Select a supported provider explicitly."
        ))
        .into());
    };
    if let Some(saved) = saved
        && !explicit_provider
        && !is_saved_provider_resolvable(saved)
    {
        return Err(CommandError::new(
            "The saved provider is unavailable. Select a supported provider explicitly.",
        )
        .into());
    }

    let provider = registry.get_provider_runtime(selected);
    let enabled = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&selected))
        .and_then(|provider| provider.enabled);
    // Every runtime can run; routability and the saved enabled flag are the real checks.
    let runnable =
        registry.is_provider_routable_in_ubume(selected, &host.env) && enabled != Some(false);
    if !inspect && !runnable {
        return Err(CommandError::new(format!(
            "{} is unavailable for execution. {}",
            provider.label(),
            provider
                .route_setup_message()
                .unwrap_or_else(|| provider.route_status())
        ))
        .into());
    }
    if !inspect
        && !explicit_provider
        && saved.is_some_and(|saved| {
            saved.metadata.provider_id.as_deref() == Some("local")
                && saved.metadata.local_backend.is_none()
        })
    {
        return Err(CommandError::new(
            "This older Local chat has no recorded backend. Select a Local backend explicitly before continuing.",
        )
        .into());
    }

    let saved_route = saved.filter(|_| !explicit_provider).map(|saved| {
        build_resumed_provider_route(
            ResumeRouteMetadata {
                backend_kind: saved.metadata.backend_kind.as_deref(),
                model_id: &saved.metadata.model_id,
                reasoning: saved.metadata.reasoning.as_deref(),
                local_backend: saved.metadata.local_backend,
            },
            selected,
            provider.backend_kind(),
        )
    });
    let route = build_provider_route(
        registry,
        selected,
        &base,
        &config,
        launch_args,
        saved_route.as_ref(),
        provider.backend_kind(),
    );
    let runtime = effective_provider_runtime(&base, &config, &route);
    if !inspect {
        assert_executable_available(
            registry,
            selected,
            &route,
            &runtime,
            &config,
            workspace_root,
            &provider.label(),
        )?;
    }

    let saved_sessions = Arc::new(Mutex::new(SavedProviderSessions {
        local_harness_session: saved.and_then(|saved| saved.metadata.local_harness_session.clone()),
        native_sessions: saved.and_then(|saved| saved.metadata.native_sessions.clone()),
    }));
    let harness_sessions = Arc::clone(&saved_sessions);
    let native_sessions = Arc::clone(&saved_sessions);
    let routed = registry.create_routed_provider(
        route.clone(),
        registry.codex_backend(),
        // An explicit --provider is a deliberate choice, so the routed provider must not
        // re-apply the legacy-Google block that the selection already bypassed.
        if explicit_provider {
            ProviderWorkspaceConfig {
                google_migration_required: None,
                ..config.clone()
            }
        } else {
            config.clone()
        },
        // Reads, not values: the saved-run layer updates these during the run.
        Some(Arc::new(move || {
            harness_sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .local_harness_session
                .clone()
        })),
        Some(Arc::new(move || {
            native_sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .native_sessions
                .clone()
        })),
    );

    Ok(HeadlessExecutionContext {
        layered,
        config,
        route,
        runtime,
        provider: routed,
        saved_sessions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignments_follow_the_reference_pattern() {
        assert!(is_assignment_to("model=x", "model"));
        assert!(is_assignment_to("model \u{a0}= x", "model"));
        assert!(!is_assignment_to("model_reasoning_effort=high", "model"));
        assert!(is_assignment_to(
            "model_reasoning_effort=high",
            "model_reasoning_effort"
        ));
        assert!(!is_assignment_to("xmodel=1", "model"));
        assert!(!is_assignment_to("model", "model"));
    }
}
