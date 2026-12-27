//! What the application works out from its state before each frame: the values the
//! reference's `App` component computes while it renders.
//!
//! [`Derived`] always belongs to the frame on screen. Handlers read it as they read
//! [`State::get`](crate::runtime::state::State::get): as last drawn. What is costly is
//! computed again only when something it depends on changed.

use ubume_core::config::layered_config::{LayeredConfigResult, apply_layered_runtime_override};
use ubume_core::config::runtime_config::{build_runtime_summary, resolve_runtime_config};
use ubume_core::config::runtime_types::{ResolvedRuntimeConfig, RuntimeConfig, RuntimeSummary};
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapabilities, CodexModelCapability, find_model_capability,
};
use ubume_core::models::model_catalog::{CatalogContext, provider_connection_key};
use ubume_core::models::reasoning_control::{KnownReasoning, ReasoningTool};
use ubume_core::provider_launcher::registry::{
    BuildProviderRegistryOptions, build_provider_registry, find_provider,
};
use ubume_core::provider_launcher::types::{ProviderConfig, ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_launcher::workspace_config::saved_model_reasoning;
use ubume_core::provider_runtime::models::route_models_to_codex_capabilities;
use ubume_core::provider_runtime::registry::{ResolveActiveRouteOptions, provider_backend_kind};
use ubume_core::provider_runtime::types::{ActiveProviderRoute, ProviderRoute};

use ubume_core::config::settings::{estimate_tokens, format_workspace_display_path};
use ubume_core::models::selection_coordinator::LocalSelectionPhase;
use ubume_core::provider_launcher::local_connection::local_backend_settings;
use ubume_core::provider_launcher::types::LocalBackendId;
use ubume_core::session::plan_flow::PlanFlowState;
use ubume_core::session::types::Screen;
use ubume_ui::chrome::composer::composer_model::{
    BottomComposerMeasureParams, measure_bottom_composer_rows,
};
use ubume_ui::layout::{StartupHeaderMode, resolve_startup_header_mode};
use ubume_ui::panels::plan_action_picker::measure_plan_action_picker_rows;
use ubume_ui::panels::text_entry_panel::measure_text_entry_panel_rows;
use ubume_ui::render::runtime_display::{
    ActiveRuntimeDisplay, ActiveRuntimeDisplayInput, build_active_runtime_display,
};

use ubume_json::Value;
use ubume_ui::theme::Theme;

use super::app_state::{AppState, Services};
use super::session_cell::SessionCell;
use crate::runtime::effects::Memo;

/// The rows the startup header is given before the composer's.
const STARTUP_INTRO_ROWS: usize = 8;

/// The route part of what [`Derived`] holds.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteModels {
    /// Identifies the connection of the active route. Everything recorded about a model is
    /// kept under this key.
    pub connection: String,
    /// The models of the active route's provider, once known.
    pub capabilities: Option<CodexModelCapabilities>,
}

/// See the module documentation.
pub struct Derived {
    /// The configuration with this session's changes on top.
    pub layered_config: LayeredConfigResult,
    /// The same with every inherited value settled.
    pub resolved_config: ResolvedRuntimeConfig,
    pub runtime_summary: RuntimeSummary,
    /// Where the next prompt goes, and with which reasoning. None is Default: the provider's
    /// own default applies.
    pub active_route: ActiveProviderRoute,
    /// The reasoning picked for the active route's model, which may be more than the model
    /// offers. Empty is Default.
    pub picked_reasoning: String,
    /// What the active route's prompts go to, which decides about reasoning levels.
    pub reasoning_tool: ReasoningTool,
    /// Every provider as the picker and the status report show it.
    pub providers: Vec<ProviderConfig>,
    pub route_models: RouteModels,
    /// Codex's models, with the level its own configuration names as their default.
    pub codex_models: Option<CodexModelCapabilities>,
    /// The provider, model and mode labels.
    pub runtime_display: ActiveRuntimeDisplay,
    /// The workspace as the user wants it named.
    pub workspace_label: String,
    /// The theme on screen: the chosen one, or the one the theme picker shows.
    pub theme: Theme,
    pub theme_name: String,
    /// The rows the composer, the plan review or its feedback box takes.
    pub composer_rows: usize,
    pub startup_header_mode: StartupHeaderMode,
    /// The reasoning that the configuration files and the command line give.
    configured_reasoning: String,
    memos: Memos,
}

#[derive(Default)]
struct Memos {
    config: Memo<(u64, u64), ()>,
    providers: Memo<(String, u64, u64), ()>,
    codex_models: Memo<(u64, String), ()>,
    models: Memo<(String, ActiveProviderRoute, u64, u64, String), ()>,
    theme: Memo<(u64, u64), ()>,
}

impl Derived {
    /// The values for the state as it starts.
    pub fn new(services: &Services, state: &AppState, session: &SessionCell) -> Derived {
        let (layered_config, resolved_config, runtime_summary) = configuration(services, state);
        let configured_reasoning = layered_config.runtime.reasoning_level.clone();
        let active_route = picked_route(
            services,
            state,
            &layered_config.runtime.model,
            &configured_reasoning,
        );
        let nothing_known = RouteModels {
            connection: String::new(),
            capabilities: None,
        };
        let mut derived = Derived {
            runtime_display: runtime_display(
                services,
                state,
                &layered_config.runtime,
                &active_route,
                &nothing_known,
            ),
            workspace_label: String::new(),
            theme: Theme::dark().clone(),
            theme_name: String::new(),
            composer_rows: 0,
            startup_header_mode: StartupHeaderMode::Large,
            providers: providers(services, state, &layered_config.runtime.model),
            route_models: nothing_known,
            codex_models: None,
            layered_config,
            resolved_config,
            runtime_summary,
            active_route,
            picked_reasoning: String::new(),
            reasoning_tool: ReasoningTool::Codex,
            configured_reasoning,
            memos: Memos::default(),
        };
        derived.update(services, state, session);
        derived
    }

    /// Brings every value up to the drawn state. Called after each commit, before effects.
    pub fn update(&mut self, services: &Services, state: &AppState, session: &SessionCell) {
        let Memos {
            config,
            providers: provider_memo,
            codex_models,
            models,
            theme: theme_memo,
        } = &mut self.memos;
        config.get(
            (
                state.base_layered_config.version(),
                state.session_runtime_override.version(),
            ),
            || {
                (
                    self.layered_config,
                    self.resolved_config,
                    self.runtime_summary,
                ) = configuration(services, state);
                self.configured_reasoning = self.layered_config.runtime.reasoning_level.clone();
            },
        );
        let model = self.layered_config.runtime.model.clone();
        let route = picked_route(services, state, &model, &self.configured_reasoning);
        let saved = state.provider_workspace_config.version();
        let nonce = state.registry_nonce.version();
        provider_memo.get((model.clone(), saved, nonce), || {
            self.providers = providers(services, state, &model);
        });
        // Signing in elsewhere changes the connection, so it is worked out for every frame.
        let connection = connection(services, state, &route);
        // Signing in and out changes it too.
        let tool = services
            .registry
            .reasoning_tool(&route, saved_provider_settings(state, route.provider_id));
        let known = state.model_capabilities.version();
        let configured = &self.configured_reasoning;
        codex_models.get((known, configured.clone()), || {
            let found = state.model_capabilities.get().clone();
            self.codex_models = found.map(|found| found.with_configured_default(configured));
        });
        models.get(
            (
                connection.clone(),
                route.clone(),
                nonce,
                known,
                configured.clone(),
            ),
            || {
                self.route_models = RouteModels {
                    capabilities: if route.provider_id == ProviderId::Openai {
                        self.codex_models.clone()
                    } else {
                        Some(capabilities(services, state, &route, tool))
                    },
                    connection,
                };
            },
        );
        self.reasoning_tool = tool;
        (self.active_route, self.picked_reasoning) =
            settled_route(route, self.reasoning_tool, &self.route_models, configured);
        // The configuration that prompts run with says the same.
        let level = self.active_route.reasoning.as_deref().unwrap_or_default();
        if self.resolved_config.reasoning_level != level {
            self.layered_config.runtime.reasoning_level = level.to_string();
            self.resolved_config.reasoning_level = level.to_string();
            self.runtime_summary = build_runtime_summary(&self.resolved_config);
        }
        self.runtime_display = runtime_display(
            services,
            state,
            &self.layered_config.runtime,
            &self.active_route,
            &self.route_models,
        );
        self.workspace_label = format_workspace_display_path(
            &services.workspace_root,
            *state.workspace_display_mode.get(),
            &services.host,
        );
        let looks = (
            state.theme_selection.version(),
            state.custom_theme.version(),
        );
        theme_memo.get(looks, || {
            self.theme_name = state.theme_selection.get().displayed().to_string();
            let custom = state.custom_theme.get().as_ref().and_then(Value::as_object);
            self.theme = Theme::resolve(&self.theme_name, custom);
        });
        self.composer_rows = composer_rows(state, session);
        let viewport = state.viewport.get();
        self.startup_header_mode = resolve_startup_header_mode(
            u16::try_from(viewport.cols).ok(),
            u16::try_from(viewport.rows).ok(),
            STARTUP_INTRO_ROWS,
            self.composer_rows,
        );
    }

    /// The configuration prompts run with.
    pub fn runtime(&self) -> &RuntimeConfig {
        &self.layered_config.runtime
    }

    /// The active route's provider as the picker shows it.
    pub fn active_provider(&self) -> Option<&ProviderConfig> {
        find_provider(&self.providers, self.active_route.provider_id)
            .or_else(|| self.providers.first())
    }

    /// The workspace's default provider as the picker shows it.
    pub fn default_provider(&self) -> Option<&ProviderConfig> {
        self.providers
            .iter()
            .find(|provider| provider.is_default)
            .or_else(|| self.providers.first())
    }

    /// What is known of the active route's model.
    pub fn model_capability(&self) -> Option<&CodexModelCapability> {
        find_model_capability(
            self.route_models.capabilities.as_ref(),
            &self.active_route.model_id,
        )
    }
}

fn configuration(
    services: &Services,
    state: &AppState,
) -> (LayeredConfigResult, ResolvedRuntimeConfig, RuntimeSummary) {
    let layered = apply_layered_runtime_override(
        state.base_layered_config.get(),
        state.session_runtime_override.get(),
        "In-session overrides",
        &services.host,
    );
    let resolved = resolve_runtime_config(&layered.runtime, services.host.platform);
    let summary = build_runtime_summary(&resolved);
    (layered, resolved, summary)
}

/// The route the next prompt will use: a resumed conversation's own, else `--model` on top of
/// the saved route until the user picks a model, else the saved route. `model` is the
/// configuration's.
///
/// Its reasoning is what was picked: the level on the command line, `configured`, until the
/// user picks one, else the one last picked for this model.
fn picked_route(
    services: &Services,
    state: &AppState,
    model: &str,
    configured: &str,
) -> ActiveProviderRoute {
    match state.conversation_route_override.get() {
        Some(route) => route.clone(),
        None => saved_route(services, state, model, configured),
    }
}

/// `route` with the reasoning its model really takes, and the reasoning that was picked. A
/// pick of Default stays one, also for a model that has a level in its name. Default means for
/// Codex what its own configuration says, `configured`, and for every other provider no level.
fn settled_route(
    mut route: ActiveProviderRoute,
    tool: ReasoningTool,
    models: &RouteModels,
    configured: &str,
) -> (ActiveProviderRoute, String) {
    let picked = route.reasoning.take().unwrap_or_default();
    let wanted = if picked.is_empty() && route.provider_id == ProviderId::Openai {
        configured
    } else {
        &picked
    };
    if !wanted.is_empty() {
        let capability = find_model_capability(models.capabilities.as_ref(), &route.model_id);
        let level = KnownReasoning::from(capability).settle(tool, wanted);
        route.reasoning = Some(level).filter(|level| !level.is_empty());
    }
    (route, picked)
}

fn saved_route(
    services: &Services,
    state: &AppState,
    model: &str,
    configured: &str,
) -> ActiveProviderRoute {
    let saved = state.provider_workspace_config.get();
    let as_launched = !state.selection_coordinator.interactive_selection;
    let reasoning_from_launch = (as_launched
        && !state.reasoning_picked
        && services.launch_args.overrides("model_reasoning_effort"))
    .then(|| configured.to_string());
    let picked = |provider: ProviderId, model: &str, server: Option<LocalBackendId>| {
        reasoning_from_launch
            .clone()
            .or_else(|| saved_model_reasoning(saved, provider, model, server))
    };
    let configured = saved.active_route.as_ref().map(|route| {
        let model_id = if as_launched && services.launch_args.model_override.is_some() {
            model.to_string()
        } else {
            route.model_id.clone()
        };
        ProviderRoute {
            provider_id: route.provider_id,
            backend_kind: route
                .backend_kind
                .unwrap_or_else(|| provider_backend_kind(route.provider_id)),
            reasoning: picked(route.provider_id, &model_id, route.local_backend),
            local_backend: route.local_backend,
            model_id,
        }
    });
    services
        .registry
        .resolve_active_provider_route(&ResolveActiveRouteOptions {
            workspace_config_active_route: configured,
            google_migration_required: saved.google_migration_required == Some(true),
            current_model: model.to_string(),
            current_reasoning: picked(ProviderId::Openai, model, None).unwrap_or_default(),
        })
}

/// The settings the workspace saved for `provider`.
pub fn saved_provider_settings(
    state: &AppState,
    provider: ProviderId,
) -> Option<&ProviderWorkspaceOverride> {
    state
        .provider_workspace_config
        .get()
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&provider))
}

fn providers(services: &Services, state: &AppState, model: &str) -> Vec<ProviderConfig> {
    services
        .registry
        .set_local_provider_config(saved_provider_settings(state, ProviderId::Local).cloned());
    build_provider_registry(
        &services.registry,
        &BuildProviderRegistryOptions {
            active_model: model,
            workspace_config: Some(state.provider_workspace_config.get()),
            diagnostics: Some(&state.provider_diagnostics),
            route_errors: Some(&state.provider_route_errors),
            env: None,
        },
    )
}

/// The connection identity of `route`, which changes with its settings and its sign-in.
fn connection(services: &Services, state: &AppState, route: &ActiveProviderRoute) -> String {
    provider_connection_key(
        &services.host,
        route.provider_id,
        &services.workspace_root,
        state.provider_workspace_config.get(),
        route.local_backend,
    )
}

/// The models of another provider than Codex.
fn capabilities(
    services: &Services,
    state: &AppState,
    route: &ActiveProviderRoute,
    tool: ReasoningTool,
) -> CodexModelCapabilities {
    let discovery = services.registry.discover_provider_models(
        route.provider_id,
        Some(&CatalogContext {
            provider_config: saved_provider_settings(state, route.provider_id).cloned(),
            local_backend: route.local_backend,
            ..CatalogContext::new(&services.workspace_root)
        }),
    );
    route_models_to_codex_capabilities(&discovery.models, &route.model_id, tool, &*services.clock)
}

/// What the runtime labels say, or what choosing a local server is waiting for.
fn runtime_display(
    services: &Services,
    state: &AppState,
    runtime: &RuntimeConfig,
    route: &ActiveProviderRoute,
    models: &RouteModels,
) -> ActiveRuntimeDisplay {
    let mode = runtime.mode.id();
    let plain = ActiveRuntimeDisplayInput {
        route,
        mode,
        tokens_used: 0.0,
        model_capability: None,
        context_metadata: None,
        is_local_runtime: false,
        connection_key: None,
        local_interaction: None,
        antigravity_models: &[],
    };
    let google_models = if route.provider_id == ProviderId::Google {
        services
            .registry
            .discover_provider_models(ProviderId::Google, None)
            .into_result()
            .models
    } else {
        Vec::new()
    };
    let pending = state.selection_coordinator.candidate.as_ref();
    if let Some((pending, local)) = pending.and_then(|pending| Some((pending, pending.local()?))) {
        let server = match pending.route().local_backend {
            Some(LocalBackendId::Unsloth) => "Unsloth",
            _ => "LM Studio",
        };
        let waiting = match local.phase {
            LocalSelectionPhase::Failed => "Connection unavailable — Enter to retry",
            LocalSelectionPhase::Picking => "Choose a model",
            _ => "Connecting…",
        };
        let label = format!("{server} / {waiting}");
        return ActiveRuntimeDisplay {
            provider_label: server.to_string(),
            model_display: label.clone(),
            model_only_display: waiting.to_string(),
            footer_model_display: label,
            context_display: String::new(),
            show_context: false,
            ..build_active_runtime_display(
                &ActiveRuntimeDisplayInput {
                    antigravity_models: &google_models,
                    ..plain
                },
                &*services.clock,
            )
        };
    }
    let settings = local_backend_settings(
        saved_provider_settings(state, ProviderId::Local),
        route.local_backend.unwrap_or(LocalBackendId::LmStudio),
    );
    let tokens = estimate_tokens(
        usize::try_from(*state.conversation_chars.get()).expect("a conversation in memory"),
    );
    build_active_runtime_display(
        &ActiveRuntimeDisplayInput {
            tokens_used: tokens as f64,
            model_capability: find_model_capability(models.capabilities.as_ref(), &route.model_id),
            context_metadata: state.active_context_metadata.get().as_ref(),
            is_local_runtime: services
                .registry
                .local()
                .is_local_runtime(route, saved_provider_settings(state, route.provider_id)),
            connection_key: Some(&models.connection),
            local_interaction: settings.interaction_mode,
            antigravity_models: &google_models,
            ..plain
        },
        &*services.clock,
    )
}

fn composer_rows(state: &AppState, session: &SessionCell) -> usize {
    let viewport = state.viewport.get();
    match state.plan_flow.get() {
        PlanFlowState::AwaitingAction { .. } => {
            return measure_plan_action_picker_rows(viewport.cols);
        }
        PlanFlowState::CollectingFeedback { .. } => return measure_text_entry_panel_rows(),
        _ => {}
    }
    let session = session.get();
    measure_bottom_composer_rows(&BottomComposerMeasureParams {
        permission_pending: state.tool_approval.get().is_some(),
        layout: viewport.layout(),
        width: if *state.screen.get() == Screen::Main {
            viewport.cols
        } else {
            viewport.content_width
        },
        ui_state: &session.ui_state,
        interrupt_hint: *state.interrupt_hint.get(),
        value: &session.input_value,
        cursor: session.cursor,
        queue_count: state.prompt_queue.items.len(),
    })
}
