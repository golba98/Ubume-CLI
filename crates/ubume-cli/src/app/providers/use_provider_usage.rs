//! Port of `src/app/providers/useProviderUsage.ts`: the state of the `/usage` panel. It holds
//! the usage reader and scope of the active route, the latest snapshot, and refreshing it.
//!
//! Usage answers are cached per scope by one usage service, so switching providers shows what
//! is already known for the new scope, and a late answer for a scope the user has left is kept
//! in the cache but not shown.

use std::cell::{OnceCell, RefCell};

use ubume_core::clock::Millis;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_launcher::types::ProviderWorkspaceOverride;
use ubume_core::provider_runtime::context_metadata::ModelContextMetadata;
use ubume_core::provider_runtime::types::ProviderRoute;
use ubume_core::session::types::Screen;
use ubume_core::usage::registry::{UsageRegistry, UsageTarget};
use ubume_core::usage::types::{LocalUsageFacts, UsageRequestContext};
use ubume_core::usage::usage_service::{UsageService, UsageViewState};

use crate::app::App;
use crate::app::state::derived::saved_provider_settings;
use crate::runtime::effects::{Effect, Memo};
use crate::runtime::event_loop::Cx;
use crate::runtime::state::State;

/// Finds the reader for a route and the provider's saved settings.
pub type ResolveUsageTarget =
    Box<dyn Fn(&ProviderRoute, Option<&ProviderWorkspaceOverride>) -> UsageTarget>;

/// The readers and the cache, made once from what the application was started with.
struct Shared {
    resolve: ResolveUsageTarget,
    service: UsageService,
}

/// What only this module remembers: what its effects last ran for, and work under way.
#[derive(Default)]
pub struct ProviderUsageHook {
    shared: OnceCell<Shared>,
    /// What the panel shows. Absent until the first effect run, which shows what the cache
    /// knows for the scope.
    view: State<Option<UsageViewState>>,
    scope_effect: Effect<String>,
    /// The reader for the route as drawn, found again only when the route or the saved
    /// settings change.
    target: RefCell<Memo<(ProviderRoute, u64), UsageTarget>>,
}

impl ProviderUsageHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        self.view.commit()
    }

    /// Uses `service` and `resolve` in place of the application's own, for tests that stand
    /// in readers. Only the first call of either kind counts, and none after the first use.
    pub fn set_seams(&self, service: UsageService, resolve: ResolveUsageTarget) -> bool {
        self.shared.set(Shared { resolve, service }).is_ok()
    }
}

fn shared(app: &App) -> &Shared {
    app.hooks.provider_usage.shared.get_or_init(|| {
        let services = &app.services;
        let registry = UsageRegistry::new(
            (*services.host).clone(),
            services.registry.anthropic().clone(),
            services.registry.local_usage().clone(),
        );
        Shared {
            resolve: Box::new(move |route, config| registry.resolve_usage_target(route, config)),
            service: UsageService::from_env(
                std::sync::Arc::clone(&services.clock),
                &services.host.env,
            ),
        }
    })
}

/// The reader, scope and effective route of the route as drawn.
fn target(app: &App) -> UsageTarget {
    let route = &app.derived.active_route;
    let config = saved_provider_settings(&app.state, route.provider_id);
    app.hooks
        .provider_usage
        .target
        .borrow_mut()
        .get(
            (route.clone(), app.state.provider_workspace_config.version()),
            || (shared(app).resolve)(route, config),
        )
        .clone()
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, _cx: &mut Cx<App>) {
    // A provider switch shows only what is known for the new scope.
    let scope = target(app).scope_key;
    if app.hooks.provider_usage.scope_effect.due(scope.clone()) {
        let view = shared(app).service.peek(&scope);
        app.hooks.provider_usage.view.replace(Some(view));
    }
}

/// What the usage panel shows: the state of the scope of the route as drawn.
pub fn usage_view(app: &App) -> UsageViewState {
    let scope = target(app).scope_key;
    let service = &shared(app).service;
    match app.hooks.provider_usage.view.get() {
        Some(view) if view.scope_key == scope => view.clone(),
        _ => service.peek(&scope),
    }
}

/// The scope the usage of the route as drawn is kept under.
pub fn usage_scope_key(app: &App) -> String {
    target(app).scope_key
}

/// When a manual refresh will ask the provider again; zero for a reader that only reads what
/// the application already holds.
pub fn usage_refresh_available_at(app: &App) -> Millis {
    if target(app).adapter.passive() {
        return 0.0;
    }
    match app.hooks.provider_usage.view.get() {
        Some(view) => view.next_refresh_at,
        None => {
            shared(app)
                .service
                .peek(&target(app).scope_key)
                .next_refresh_at
        }
    }
}

/// What a local route's usage is read against: the model, its server and its context window,
/// when the metadata is for this very model.
fn local_facts(
    app: &App,
    route: &ProviderRoute,
    metadata: Option<&ModelContextMetadata>,
) -> Option<LocalUsageFacts> {
    if !matches!(
        route.provider_id,
        ProviderId::Local | ProviderId::CodexaNative | ProviderId::CodexaCupy
    ) {
        return None;
    }
    let saved = saved_provider_settings(&app.state, route.provider_id);
    let metadata = metadata.filter(|metadata| {
        metadata.provider_id == route.provider_id && metadata.model_id == route.model_id
    });
    Some(LocalUsageFacts {
        model_id: route.model_id.clone(),
        local_backend: route
            .local_backend
            .or_else(|| saved.and_then(|saved| saved.local_backend)),
        is_local_inference: app.services.registry.local().is_local_runtime(route, saved),
        context_window: metadata.and_then(|metadata| metadata.context_length),
        context_confidence: metadata.map(|metadata| metadata.confidence),
    })
}

/// Opens the usage screen and asks for the usage.
pub fn open_usage_panel(app: &mut App, cx: &mut Cx<App>) {
    app.state.screen.set(Screen::UsagePanel);
    refresh_usage(app, cx);
}

/// Asks the provider for its usage again, unless it was asked recently. The answer is shown
/// when it arrives, if the user is still on the same scope.
pub fn refresh_usage(app: &mut App, cx: &mut Cx<App>) {
    let target = target(app);
    let route = &app.derived.active_route;
    let config = app.state.provider_workspace_config.get();
    let context = UsageRequestContext {
        route: target.route.clone(),
        provider_config: saved_provider_settings(&app.state, route.provider_id).cloned(),
        workspace_root: app.services.workspace_root.clone(),
        scope_key: target.scope_key.clone(),
        local_facts: local_facts(app, route, app.state.active_context_metadata.get().as_ref()),
        google_migration_required: Some(
            target.route.provider_id == ProviderId::Google
                && config.google_migration_required == Some(true),
        ),
    };
    let service = &shared(app).service;
    let pending = service.start(target.adapter.clone(), context, None);
    let view = service.peek(&target.scope_key);
    app.hooks.provider_usage.view.replace(Some(view));
    cx.spawn(
        "usage",
        move || pending.wait(),
        |app, _cx, next| {
            // Results for a scope the user has since left stay cached but never show.
            if usage_scope_key(app) == next.scope_key {
                app.hooks.provider_usage.view.replace(Some(next));
            }
        },
    );
}
