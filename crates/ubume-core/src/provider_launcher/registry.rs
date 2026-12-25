//! The records the provider picker shows, built from what the runtimes report, the
//! workspace's saved overrides, discovery results and the default and active routes.

use indexmap::IndexMap;
use ubume_json::{Tri, Value};
use ubume_text::js;

use super::types::{
    ProviderBackendType, ProviderCommandOverride, ProviderConfig, ProviderId,
    ProviderLaunchCommand, ProviderRouteMode, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use crate::config::settings::DEFAULT_MODEL;
use crate::env::Env;
use crate::provider_runtime::capability_profile::ResolveModelCapabilityProfileOptions;
use crate::provider_runtime::codexa_native::{CODEXA_CUPY_MODEL_ID, CODEXA_NATIVE_MODEL_ID};
use crate::provider_runtime::context_metadata::{
    ContextLengthSource, ResolveModelContextLengthOptions, format_context_length,
};
use crate::provider_runtime::registry::ProviderRegistry;
use crate::provider_runtime::types::{DiagnosticValue, Diagnostics};
use crate::version::channel::is_local_dev_channel;

/// Every provider in the order the picker lists them.
const ALL_PROVIDER_ORDER: [ProviderId; 7] = [
    ProviderId::Openai,
    ProviderId::Anthropic,
    ProviderId::Google,
    ProviderId::Mistral,
    ProviderId::CodexaNative,
    ProviderId::CodexaCupy,
    ProviderId::Local,
];

/// The provider used when nothing else is chosen.
const DEFAULT_PROVIDER_ID: ProviderId = ProviderId::Openai;

/// The providers the picker lists: the two native development providers only on the
/// development channel.
pub fn get_provider_order(env: &Env) -> Vec<ProviderId> {
    ALL_PROVIDER_ORDER
        .into_iter()
        .filter(|id| {
            is_local_dev_channel(env)
                || !matches!(id, ProviderId::CodexaNative | ProviderId::CodexaCupy)
        })
        .collect()
}

/// What a provider shows before its saved overrides and discovery are applied.
struct ProviderDefault {
    display_name: &'static str,
    /// The model label, given the model of the OpenAI route.
    current_model: fn(&str) -> String,
    backend_type: ProviderBackendType,
    enabled: bool,
    launch_command: Option<ProviderLaunchCommand>,
}

fn launch(executable: &str) -> Option<ProviderLaunchCommand> {
    Some(ProviderLaunchCommand {
        executable: executable.to_string(),
        args: Vec::new(),
    })
}

fn provider_default(id: ProviderId, env: &Env) -> ProviderDefault {
    match id {
        ProviderId::Openai => ProviderDefault {
            display_name: "OpenAI",
            current_model: |active| active.to_string(),
            backend_type: ProviderBackendType::CodexCliAuth,
            enabled: true,
            launch_command: launch("codex"),
        },
        ProviderId::Anthropic => ProviderDefault {
            display_name: "Anthropic",
            current_model: |_| "Claude Code default".to_string(),
            backend_type: ProviderBackendType::ClaudeCodeAuth,
            enabled: true,
            launch_command: launch("claude"),
        },
        ProviderId::Google => ProviderDefault {
            display_name: "Google",
            current_model: |_| "Google default".to_string(),
            backend_type: ProviderBackendType::AntigravityCliAuth,
            enabled: true,
            launch_command: launch(env.get("AGY_EXECUTABLE").unwrap_or("agy")),
        },
        ProviderId::Local => ProviderDefault {
            display_name: "Local",
            current_model: |_| "Local default".to_string(),
            backend_type: ProviderBackendType::LocalOpenaiCompatible,
            enabled: false,
            launch_command: None,
        },
        ProviderId::CodexaNative => ProviderDefault {
            display_name: "ubume-PyTorch",
            current_model: |_| CODEXA_NATIVE_MODEL_ID.to_string(),
            backend_type: ProviderBackendType::CodexaNativePytorch,
            enabled: false,
            launch_command: None,
        },
        ProviderId::CodexaCupy => ProviderDefault {
            display_name: "CuPy",
            current_model: |_| CODEXA_CUPY_MODEL_ID.to_string(),
            backend_type: ProviderBackendType::CodexaCupy,
            enabled: false,
            launch_command: None,
        },
        ProviderId::Mistral => ProviderDefault {
            display_name: "Mistral Vibe CLI",
            current_model: |_| "Vibe default".to_string(),
            backend_type: ProviderBackendType::MistralVibeCliAuth,
            enabled: true,
            launch_command: launch("vibe"),
        },
    }
}

/// The launch command a saved override sets: `None` when it sets none, `Some(None)` when it
/// removes the command, and the trimmed command otherwise.
fn normalize_launch_command(
    command: &Tri<ProviderCommandOverride>,
) -> Option<Option<ProviderLaunchCommand>> {
    match command {
        Tri::Absent => None,
        Tri::Null => Some(None),
        Tri::Value(ProviderCommandOverride::Executable(text)) => {
            let executable = js::trim(text);
            Some((!executable.is_empty()).then(|| ProviderLaunchCommand {
                executable: executable.to_string(),
                args: Vec::new(),
            }))
        }
        Tri::Value(ProviderCommandOverride::Command(command)) => {
            let executable = js::trim(&command.executable);
            Some((!executable.is_empty()).then(|| ProviderLaunchCommand {
                executable: executable.to_string(),
                args: command.args.clone(),
            }))
        }
    }
}

fn apply_override(
    provider: ProviderConfig,
    saved: Option<&ProviderWorkspaceOverride>,
    env: &Env,
) -> ProviderConfig {
    let Some(saved) = saved else {
        return provider;
    };
    let launch_command = normalize_launch_command(&saved.command);
    let next_command = if provider.id == ProviderId::Google {
        launch(
            saved
                .antigravity_command_path
                .as_deref()
                .or_else(|| env.get("AGY_EXECUTABLE"))
                .unwrap_or("agy"),
        )
    } else {
        launch_command.unwrap_or_else(|| provider.launch_command.clone())
    };
    let next_enabled = match saved.enabled {
        Some(enabled) if provider.id == ProviderId::Local => provider.enabled && enabled,
        Some(enabled) => enabled,
        None => provider.enabled,
    };
    let override_model = saved
        .current_model
        .as_deref()
        .map(js::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_string);
    let status_label = if !next_enabled {
        "Disabled".to_string()
    } else if provider.route_mode == ProviderRouteMode::LaunchOnly {
        provider.status_label.clone()
    } else if provider
        .route_unavailable_reason
        .as_deref()
        .is_some_and(|reason| !reason.is_empty())
    {
        "Needs config".to_string()
    } else {
        "Enabled".to_string()
    };
    ProviderConfig {
        current_model: match override_model {
            Some(model) if provider.id != ProviderId::Local => model,
            _ => provider.current_model.clone(),
        },
        enabled: next_enabled,
        launch_command: next_command,
        status_label,
        ..provider
    }
}

/// Whether a saved identifier names a provider this version knows, development-only ones
/// included.
pub fn is_known_provider_id(value: &str) -> bool {
    ProviderId::from_id(value).is_some()
}

/// The workspace's default provider: the saved one when it is known and, for the PyTorch
/// route, available on this channel; else OpenAI.
pub fn get_default_provider_id(config: Option<&ProviderWorkspaceConfig>, env: &Env) -> ProviderId {
    match config.and_then(|config| config.workspace_default_provider_id) {
        Some(id) if id != ProviderId::CodexaNative || is_local_dev_channel(env) => id,
        _ => DEFAULT_PROVIDER_ID,
    }
}

fn get_active_route_provider_id(
    registry: &ProviderRegistry,
    config: Option<&ProviderWorkspaceConfig>,
    env: &Env,
) -> ProviderId {
    match config
        .and_then(|config| config.active_route.as_ref())
        .map(|route| route.provider_id)
    {
        Some(id) if registry.is_provider_routable_in_ubume(id, env) => id,
        _ => DEFAULT_PROVIDER_ID,
    }
}

/// What [`build_provider_registry`] is given.
#[derive(Debug, Clone, Default)]
pub struct BuildProviderRegistryOptions<'a> {
    /// The model of the OpenAI route.
    pub active_model: &'a str,
    /// The workspace's saved choices.
    pub workspace_config: Option<&'a ProviderWorkspaceConfig>,
    /// Facts gathered while checking each provider, by provider id.
    pub diagnostics: Option<&'a IndexMap<String, Diagnostics>>,
    /// Why a provider's route could not be set up, by provider id.
    pub route_errors: Option<&'a IndexMap<String, String>>,
    /// The environment that decides the channel; the host's when absent.
    pub env: Option<&'a Env>,
}

/// Builds the picker's records from the runtimes' own reports and the workspace's saved
/// preferences. It also hands the saved Local and PyTorch settings to those runtimes, so
/// what they report is for this workspace.
pub fn build_provider_registry(
    registry: &ProviderRegistry,
    options: &BuildProviderRegistryOptions<'_>,
) -> Vec<ProviderConfig> {
    let env = options.env.unwrap_or(&registry.host().env);
    let config = options.workspace_config;
    let default_provider_id = get_default_provider_id(config, env);
    let active_route_provider_id = get_active_route_provider_id(registry, config, env);
    let saved_overrides = |id: ProviderId| {
        config
            .and_then(|config| config.providers.as_ref())
            .and_then(|providers| providers.get(&id))
    };

    get_provider_order(env)
        .into_iter()
        .map(|id| {
            if id == ProviderId::CodexaNative {
                registry.set_codexa_native_config(
                    saved_overrides(id).and_then(|saved| saved.codexa_native.clone()),
                );
            }
            if id == ProviderId::Local {
                registry.set_local_provider_config(saved_overrides(id).cloned());
            }
            let defaults = provider_default(id, env);
            let runtime = registry.get_provider_runtime(id);
            let discovery = match id {
                ProviderId::CodexaNative => {
                    crate::provider_runtime::registry::ModelDiscovery::Fresh(Box::new(
                        registry.discover_codexa_native_models(env),
                    ))
                }
                ProviderId::CodexaCupy => crate::provider_runtime::registry::ModelDiscovery::Fresh(
                    Box::new(registry.discover_codexa_cupy_models(env)),
                ),
                _ => registry.discover_provider_models(id, None),
            };

            let active_route = config.and_then(|config| config.active_route.as_ref());
            let this_route = active_route.filter(|route| route.provider_id == id);
            let mut current_model_label = match this_route {
                Some(route) => route.model_id.clone(),
                None => registry.get_default_route_model(
                    id,
                    &if id == ProviderId::Openai {
                        DEFAULT_MODEL.to_string()
                    } else {
                        (defaults.current_model)(options.active_model)
                    },
                ),
            };

            if id == ProviderId::Local {
                let selected_model = match discovery
                    .diagnostics
                    .as_ref()
                    .and_then(|diagnostics| diagnostics.get("selectedModel"))
                {
                    Some(DiagnosticValue::Text(text)) if !js::trim(text).is_empty() => {
                        Some(js::trim(text).to_string())
                    }
                    _ => discovery.models.first().map(|model| model.model_id.clone()),
                };
                if let Some(model) = selected_model.filter(|model| !model.is_empty()) {
                    current_model_label = model;
                }
            }

            let raw_metadata: Option<&Value> = discovery
                .models
                .iter()
                .find(|model| model.model_id == current_model_label)
                .and_then(|model| match &model.raw {
                    Tri::Absent => None,
                    Tri::Null => Some(&Value::Null),
                    Tri::Value(raw) => Some(raw),
                });
            let provider_config = saved_overrides(id);
            let context_metadata =
                registry
                    .context_cache()
                    .resolve_cached(&ResolveModelContextLengthOptions {
                        provider_id: id,
                        model_id: &current_model_label,
                        provider_config,
                        raw_metadata,
                        connection_key: None,
                    });
            let context_source = if context_metadata.source == ContextLengthSource::KnownRegistry {
                "registry".to_string()
            } else {
                context_metadata.source.id().to_string()
            };
            let mut capability_profile =
                registry
                    .capability_cache()
                    .resolve(&ResolveModelCapabilityProfileOptions {
                        provider_id: id,
                        model_id: &current_model_label,
                        provider_config,
                        raw_metadata,
                        connection_key: None,
                    });
            if id == ProviderId::Google {
                capability_profile.supports_streaming = Some(false);
                capability_profile.supports_vision = Some(false);
            }

            let route_unavailable_reason: Option<String> = if runtime.route_available() {
                if registry.is_provider_route_configured(id, env) {
                    None
                } else {
                    Some(
                        options
                            .route_errors
                            .and_then(|errors| errors.get(id.id()).cloned())
                            .or_else(|| discovery.message.clone())
                            .unwrap_or_else(|| registry.get_provider_route_setup_message(id)),
                    )
                }
            } else {
                Some(runtime.route_status())
            };
            let reason_present = route_unavailable_reason
                .as_deref()
                .is_some_and(|reason| !reason.is_empty());

            let enabled = match id {
                ProviderId::CodexaNative | ProviderId::CodexaCupy => is_local_dev_channel(env),
                ProviderId::Local => {
                    discovery.status == crate::provider_runtime::types::RouteReadiness::Ready
                }
                _ => defaults.enabled,
            };

            let route_diagnostics = options
                .diagnostics
                .and_then(|diagnostics| diagnostics.get(id.id()));
            let availability_status = match route_diagnostics
                .and_then(|diagnostics| diagnostics.get("availabilityStatus"))
            {
                Some(DiagnosticValue::Text(text)) => Some(text.as_str()),
                _ => None,
            };
            let status_label = match id {
                ProviderId::Mistral => match availability_status {
                    Some("checking") => "Checking",
                    Some("unavailable") => "Missing",
                    _ if reason_present => "Needs config",
                    _ => "Enabled",
                },
                ProviderId::Local => {
                    if discovery.status == crate::provider_runtime::types::RouteReadiness::Ready {
                        "Enabled"
                    } else {
                        "Disabled"
                    }
                }
                _ if !enabled => "Disabled",
                _ if reason_present => "Needs config",
                _ => "Enabled",
            };

            let provider = ProviderConfig {
                id,
                display_name: defaults.display_name.to_string(),
                current_model: current_model_label,
                context_length_label: Some(format_context_length(
                    context_metadata.context_length.map(|length| length as f64),
                )),
                context_length_source: Some(context_source),
                capability_profile: Some(capability_profile),
                // Keep the provider's stable backend identity even when discovery reports
                // missing local model files. Availability is represented separately by the
                // status label and the unavailable reason.
                backend_type: match id {
                    ProviderId::Google | ProviderId::CodexaNative | ProviderId::CodexaCupy => {
                        defaults.backend_type
                    }
                    _ => ProviderBackendType::from_id(discovery.backend_kind.id())
                        .unwrap_or(defaults.backend_type),
                },
                route_mode: if runtime.route_available() {
                    ProviderRouteMode::InUbume
                } else {
                    ProviderRouteMode::LaunchOnly
                },
                enabled,
                status_label: status_label.to_string(),
                launch_command: defaults.launch_command.clone(),
                is_default: id == default_provider_id,
                is_active_route: id == active_route_provider_id,
                route_unavailable_reason,
                route_diagnostics: route_diagnostics.cloned(),
            };
            apply_override(provider, saved_overrides(id), env)
        })
        .collect()
}

/// The picker's record for a provider; nothing is resolved or launched.
pub fn find_provider(
    providers: &[ProviderConfig],
    provider_id: ProviderId,
) -> Option<&ProviderConfig> {
    providers.iter().find(|provider| provider.id == provider_id)
}
