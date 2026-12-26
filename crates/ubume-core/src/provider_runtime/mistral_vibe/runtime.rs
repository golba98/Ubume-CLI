//! Mistral Vibe behind the shared provider interface: route checks, live model refresh and
//! handing the terminal to the native CLI.

use super::super::types::{
    DiagnosticValue, Diagnostics, InventoryFreshness, ProviderBackendKind,
    ProviderModelDiscoveryResult, ProviderRouteValidationRequest, ProviderRouteValidationResult,
    ProviderRuntime, RefreshModelsOptions, RouteReadiness,
};
use super::super::vibe_effective_models::{ProbeVibeOptions, probe_vibe_effective_models};
use super::models::{
    VibeEffectiveModels, detect_vibe_active_model, discover_mistral_vibe_models,
    mistral_context_key, parse_vibe_effective_models,
};
use super::run::{MistralVibeDeps, run_mistral_vibe};
use crate::cancel::CancelToken;
use crate::executables::executable_resolver::{VibeResolveOptions, resolve_vibe_executable};
use crate::host::Host;
use crate::process::process_validation::RealFiles;
use crate::provider_launcher::launcher::{
    LaunchCliOptions, ProviderLaunchResult, launch_provider_cli,
};
use crate::provider_launcher::types::{ProviderConfig, ProviderId, ProviderLaunchCommand};
use crate::provider_runtime::types::ProviderChatRequest;
use crate::providers::types::SharedRunHandlers;

/// Shown when `vibe` cannot be found.
pub const MISTRAL_VIBE_MISSING_MESSAGE: &str = "`vibe` is not available. Install Mistral Vibe CLI and authenticate it with `vibe --setup`, then try again.";

/// Shown when Vibe reports missing or rejected credentials.
pub const MISTRAL_VIBE_AUTH_MESSAGE: &str =
    "Mistral Vibe CLI is not authenticated. Run `vibe` in a terminal and sign in, then retry.";

/// Finds `vibe` for a folder; an error is an invalid configured executable.
pub type ResolveVibeRef<'a> = dyn Fn(&str) -> Result<Option<String>, String> + 'a;

fn resolve_vibe(cwd: &str, host: &Host) -> Result<Option<String>, String> {
    resolve_vibe_executable(
        VibeResolveOptions {
            cwd: Some(cwd),
            platform: None,
            run_shell_command: None,
            run_command: None,
        },
        host,
        &RealFiles,
    )
}

/// Hands the terminal to the native Vibe CLI. `resolve_executable` finds `vibe` for a folder,
/// [`resolve_vibe_executable`] when absent; an error from it is returned as is.
pub fn launch_mistral_vibe_cli(
    provider: &ProviderConfig,
    cwd: &str,
    options: LaunchCliOptions<'_>,
    resolve_executable: Option<&ResolveVibeRef<'_>>,
    host: &Host,
) -> Result<ProviderLaunchResult, String> {
    let executable = match resolve_executable {
        Some(resolve) => resolve(cwd)?,
        None => resolve_vibe(cwd, host)?,
    };
    let Some(executable) = executable.filter(|executable| !executable.is_empty()) else {
        return Ok(ProviderLaunchResult::MissingCommand {
            message: MISTRAL_VIBE_MISSING_MESSAGE.to_string(),
        });
    };
    let provider = ProviderConfig {
        launch_command: Some(ProviderLaunchCommand {
            executable,
            args: Vec::new(),
        }),
        ..provider.clone()
    };
    Ok(launch_provider_cli(&provider, cwd, options, host))
}

/// Checks that `vibe` can be found and reports the configured model; signing in is left to
/// the run.
pub fn validate_mistral_vibe_route(
    cwd: &str,
    resolve_executable: Option<&ResolveVibeRef<'_>>,
    host: &Host,
) -> Result<ProviderRouteValidationResult, String> {
    let executable = match resolve_executable {
        Some(resolve) => resolve(cwd)?,
        None => resolve_vibe(cwd, host)?,
    };
    let Some(executable) = executable.filter(|executable| !executable.is_empty()) else {
        let mut diagnostics = Diagnostics::new();
        diagnostics.insert("resolvedCommand".to_string(), DiagnosticValue::Null);
        return Ok(ProviderRouteValidationResult {
            discovery: None,
            failure: None,
            status: RouteReadiness::NotConfigured,
            provider_id: ProviderId::Mistral,
            backend_kind: ProviderBackendKind::Unavailable,
            message: Some(MISTRAL_VIBE_MISSING_MESSAGE.to_string()),
            diagnostics: Some(diagnostics),
        });
    };
    let detected = detect_vibe_active_model(cwd, host);
    let mut diagnostics = Diagnostics::new();
    diagnostics.insert(
        "resolvedCommand".to_string(),
        DiagnosticValue::Text(executable),
    );
    diagnostics.insert(
        "selectedModel".to_string(),
        DiagnosticValue::Text(detected.model_id),
    );
    diagnostics.insert(
        "modelSource".to_string(),
        DiagnosticValue::Text(detected.source.id().to_string()),
    );
    Ok(ProviderRouteValidationResult {
        discovery: None,
        failure: None,
        status: RouteReadiness::Ready,
        provider_id: ProviderId::Mistral,
        backend_kind: ProviderBackendKind::MistralVibeCliAuth,
        message: Some("Mistral Vibe CLI is available.".to_string()),
        diagnostics: Some(diagnostics),
    })
}

/// The Mistral Vibe provider. It owns the model lists live refreshes read.
#[derive(Clone)]
pub struct MistralVibeRuntime {
    deps: MistralVibeDeps,
    effective: VibeEffectiveModels,
}

impl MistralVibeRuntime {
    /// The provider on the real surroundings of `host`.
    pub fn new(host: Host) -> MistralVibeRuntime {
        MistralVibeRuntime::with_deps(MistralVibeDeps::new(host))
    }

    /// The provider on the given surroundings; runs share its effective model lists.
    pub fn with_deps(deps: MistralVibeDeps) -> MistralVibeRuntime {
        let effective = deps.effective.clone().unwrap_or_default();
        MistralVibeRuntime {
            deps: MistralVibeDeps {
                effective: Some(effective.clone()),
                ..deps
            },
            effective,
        }
    }

    /// The model lists live refreshes stored.
    pub fn effective_models(&self) -> &VibeEffectiveModels {
        &self.effective
    }

    fn host(&self) -> &Host {
        &self.deps.host
    }

    fn resolve(&self, cwd: &str) -> Result<Option<String>, String> {
        match &self.deps.resolve_executable {
            Some(resolve) => resolve(cwd),
            None => resolve_vibe(cwd, self.host()),
        }
    }
}

impl ProviderRuntime for MistralVibeRuntime {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Mistral
    }

    fn label(&self) -> String {
        "Mistral Vibe CLI".to_string()
    }

    fn model_picker_label(&self) -> Option<String> {
        Some("Mistral Vibe".to_string())
    }

    fn backend_kind(&self) -> ProviderBackendKind {
        ProviderBackendKind::MistralVibeCliAuth
    }

    fn route_available(&self) -> bool {
        true
    }

    fn route_status(&self) -> String {
        "Uses the Mistral Vibe CLI (vibe -p) with your existing vibe authentication.".to_string()
    }

    fn route_setup_message(&self) -> Option<String> {
        Some(MISTRAL_VIBE_MISSING_MESSAGE.to_string())
    }

    fn launch_available(&self) -> bool {
        true
    }

    fn validate_route(
        &self,
        request: &ProviderRouteValidationRequest,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        let resolve = |cwd: &str| self.resolve(cwd);
        Some(validate_mistral_vibe_route(
            &request.workspace_root,
            Some(&resolve),
            self.host(),
        ))
    }

    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        let host = self.host();
        discover_mistral_vibe_models(&host.cwd, host, Some(&self.effective))
    }

    fn refresh_models(
        &self,
        options: &RefreshModelsOptions,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        let host = self.host();
        let cwd = &options.cwd;
        let executable = match self.resolve(cwd) {
            Err(error) => return Some(Err(error)),
            Ok(Some(executable)) if !executable.is_empty() => executable,
            Ok(_) => {
                return Some(Ok(ProviderModelDiscoveryResult {
                    complete: None,
                    status: RouteReadiness::NotConfigured,
                    provider_id: ProviderId::Mistral,
                    backend_kind: ProviderBackendKind::Unavailable,
                    models: Vec::new(),
                    message: Some(MISTRAL_VIBE_MISSING_MESSAGE.to_string()),
                    diagnostics: None,
                    local_backend: None,
                    freshness: None,
                    refresh_state: None,
                    verified_at: None,
                }));
            }
        };
        let context_key = mistral_context_key(cwd, host);
        let probed = probe_vibe_effective_models(
            &ProbeVibeOptions {
                executable: &executable,
                cwd,
                signal: Some(cancel),
                run_command: None,
            },
            host,
        )
        .and_then(|payload| parse_vibe_effective_models(&payload));
        Some(Ok(match probed {
            Ok(discovery) => {
                if !cancel.is_cancelled() && context_key == mistral_context_key(cwd, host) {
                    self.effective.set(context_key, discovery.clone());
                }
                ProviderModelDiscoveryResult {
                    complete: Some(true),
                    ..discovery
                }
            }
            Err(_) => ProviderModelDiscoveryResult {
                freshness: Some(InventoryFreshness::Unverified),
                message: Some(
                    "Effective Vibe configuration could not be read. Showing configured models only; refresh after checking your Vibe installation."
                        .to_string(),
                ),
                ..discover_mistral_vibe_models(cwd, host, Some(&self.effective))
            },
        }))
    }

    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        Some(run_mistral_vibe(request, handlers, self.deps.clone()))
    }
}
