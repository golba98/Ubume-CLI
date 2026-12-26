//! Port of `src/app/providers/useActiveProviderRoute.ts`: what happens when the provider the
//! next prompt goes to changes. The route itself, the provider list and the labels are in
//! [`Derived`](crate::app::state::derived::Derived).
//!
//! Effects, in the order the reference declares them:
//! - Closing a Local harness session when the route moves away from Local. While a run is
//!   active the close waits for that run's final checkpoint capture; otherwise it is chained
//!   on `stopping`, which every later switch waits for.
//! - Resetting the external CLI status when the provider changes.

use std::cell::RefCell;
use std::sync::Arc;

use ubume_core::perf::{Channel, trace};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::{DiagnosticValue, ProviderRoute, RuntimeAvailability};
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::types::ExternalCliStatus;
use ubume_text::js;

use super::route_status::RouteStatusDependencies;
use crate::app::App;
use crate::runtime::effects::{Effect, Memo};
use crate::runtime::event_loop::Cx;
use crate::runtime::later::Later;

/// What only this module remembers: what its effects last ran for, and work under way.
#[derive(Default)]
pub struct ActiveProviderRouteHook {
    /// The route as of the last run of the first effect.
    previous_route: Option<ProviderRoute>,
    route_effect: Effect<ProviderRoute>,
    provider_effect: Effect<ProviderId>,
    /// The report `/status` shows, kept while what it depends on is unchanged.
    pub(super) route_status: RefCell<Memo<RouteStatusDependencies, String>>,
}

impl ActiveProviderRouteHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// Whether the route moved to another provider, model or local server.
fn route_changed(previous: &ProviderRoute, next: &ProviderRoute) -> bool {
    previous.provider_id != next.provider_id
        || previous.model_id != next.model_id
        || previous.local_backend != next.local_backend
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, cx: &mut Cx<App>) {
    let route = app.derived.active_route.clone();
    if app
        .hooks
        .active_provider_route
        .route_effect
        .due(route.clone())
    {
        let previous = app
            .hooks
            .active_provider_route
            .previous_route
            .replace(route.clone())
            .unwrap_or_else(|| route.clone());
        if route_changed(&previous, &route) && previous.provider_id == ProviderId::Local {
            let session_id = app
                .state
                .active_conversation
                .as_ref()
                .and_then(|conversation| conversation.metadata.local_harness_session.as_ref())
                .map(|session| session.session_id.clone());
            if app.state.active_run_id.is_some() {
                // The running turn still uses the session; the run's final checkpoint capture
                // closes it afterwards.
                app.state.deferred_route_close = session_id;
            } else {
                close_after_stopping(app, cx, session_id);
            }
        }
    }
    // A different provider has its own external CLI; its readiness is unknown.
    if app
        .hooks
        .active_provider_route
        .provider_effect
        .due(route.provider_id)
    {
        app.dispatch(SessionAction::SetExternalCliStatus(ExternalCliStatus::Idle));
    }
}

/// Closes a Local harness session once everything already stopping has stopped, and makes
/// `stopping` known only after that. Closing waits for the harness, so it runs on a thread of
/// its own.
fn close_after_stopping(app: &mut App, cx: &mut Cx<App>, session_id: Option<String>) {
    let previous = app.state.stopping.clone();
    let closed: Later<App, ()> = Later::new();
    app.state.stopping = closed.clone();
    let harness = Arc::clone(app.services.registry.local_harness());
    previous.then(cx, move |_, cx, ()| {
        let session = session_id
            .filter(|id| !id.is_empty())
            .filter(|_| harness.is_local_harness_runtime_requested());
        match session {
            Some(id) => cx.spawn(
                "local-harness-close",
                move || {
                    // A session that cannot be closed is already gone as far as the user
                    // can tell.
                    let _ = harness.close_local_harness_session(Some(&id));
                },
                move |_, cx, ()| closed.settle(cx, ()),
            ),
            None => closed.settle(cx, ()),
        }
    });
}

/// Records whether a provider can be used, which the provider list then shows. The model named
/// in its record is kept; without one it is the active route's, if the route is this
/// provider's.
pub fn mark_provider_availability(
    app: &mut App,
    provider: ProviderId,
    availability: RuntimeAvailability,
    reason: &str,
) {
    let route = &app.derived.active_route;
    let record = app
        .state
        .provider_diagnostics
        .entry(provider.id().to_string())
        .or_default();
    let recorded = match record.get("selectedModel") {
        Some(DiagnosticValue::Text(model)) => js::trim(model),
        _ => "",
    };
    let selected = if !recorded.is_empty() {
        DiagnosticValue::Text(recorded.to_string())
    } else if route.provider_id == provider {
        DiagnosticValue::Text(route.model_id.clone())
    } else {
        DiagnosticValue::Null
    };
    let status = DiagnosticValue::Text(availability.id().to_string());
    record.insert("selectedModel".to_string(), selected.clone());
    record.insert("availabilityStatus".to_string(), status.clone());
    record.insert("endpointCheckResult".to_string(), status);
    trace(Channel::ModelState, "provider_availability_marked", || {
        ubume_json::json!({
            "providerId": provider.id(),
            "selectedModel": selected,
            "availability": availability.id(),
            "reason": reason,
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    });
    app.state.registry_nonce.update(|nonce| nonce + 1);
}
