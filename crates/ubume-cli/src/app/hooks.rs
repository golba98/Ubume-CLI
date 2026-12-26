//! What each module of the application remembers for itself, and the order of their effects.

use ubume_core::session::types::Screen;
use ubume_ui::input::focus::FocusTargetId;

use super::conversation::use_active_conversation::{self, ActiveConversationHook};
use super::conversation::use_resume_flows::{self, ResumeFlowsHook};
use super::conversation::use_startup_notices::{self, StartupNoticesHook};
use super::lifecycle::use_app_debug_tracing::{self, AppDebugTracingHook};
use super::lifecycle::use_app_lifecycle_effects::{self, AppLifecycleHook};
use super::lifecycle::use_focus_routing::{self, FocusRoutingHook};
use super::lifecycle::use_terminal_ui_state::{self, TerminalUiStateHook};
use super::lifecycle::use_update_check::{self, UpdateCheckHook};
use super::models::use_active_model_metadata::{self, ActiveModelMetadataHook};
use super::models::use_model_catalog::{self, ModelCatalogRefreshHook};
use super::models::use_model_selection::{self, ModelSelectionHook};
use super::models::use_open_ai_model_reconcile::{self, OpenAiModelReconcileHook};
use super::providers::use_active_provider_route::{self, ActiveProviderRouteHook};
use super::providers::use_provider_route::{self, ProviderRoutingHook};
use super::providers::use_provider_usage::{self, ProviderUsageHook};
use super::run::use_plan_flow::{self, PlanFlowHook};
use super::{App, screen};
use crate::runtime::event_loop::Cx;

/// The state only one module uses, named after the module.
#[derive(Default)]
pub struct Hooks {
    pub active_provider_route: ActiveProviderRouteHook,
    pub active_model_metadata: ActiveModelMetadataHook,
    pub terminal_ui_state: TerminalUiStateHook,
    pub app_debug_tracing: AppDebugTracingHook,
    pub app_lifecycle_effects: AppLifecycleHook,
    pub focus_routing: FocusRoutingHook,
    pub active_conversation: ActiveConversationHook,
    pub resume_flows: ResumeFlowsHook,
    pub startup_notices: StartupNoticesHook,
    pub model_catalog: ModelCatalogRefreshHook,
    pub update_check: UpdateCheckHook,
    pub open_ai_model_reconcile: OpenAiModelReconcileHook,
    pub model_selection: ModelSelectionHook,
    pub provider_route: ProviderRoutingHook,
    pub plan_flow: PlanFlowHook,
    pub provider_usage: ProviderUsageHook,
}

impl Hooks {
    /// Commits the drawn state of every module. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        let changed = [
            self.active_provider_route.commit(),
            self.active_model_metadata.commit(),
            self.terminal_ui_state.commit(),
            self.app_debug_tracing.commit(),
            self.app_lifecycle_effects.commit(),
            self.focus_routing.commit(),
            self.active_conversation.commit(),
            self.resume_flows.commit(),
            self.startup_notices.commit(),
            self.model_catalog.commit(),
            self.update_check.commit(),
            self.open_ai_model_reconcile.commit(),
            self.model_selection.commit(),
            self.provider_route.commit(),
            self.plan_flow.commit(),
            self.provider_usage.commit(),
        ];
        changed.contains(&true)
    }
}

/// Runs the effects that are due. The order is the reference's and it matters: an effect sees
/// what the effects before it changed in refs, and timers set first fire first.
pub fn run_effects(app: &mut App, cx: &mut Cx<App>) {
    screen::repaint_home(app);
    use_active_provider_route::effects(app, cx);
    use_active_model_metadata::effects(app, cx);
    focus_after_run(app);
    use_terminal_ui_state::effects(app, cx);
    use_app_debug_tracing::effects(app, cx);
    use_app_lifecycle_effects::effects(app, cx);
    use_focus_routing::effects(app, cx);
    use_active_conversation::effects(app, cx);
    use_resume_flows::effects(app, cx);
    use_startup_notices::effects(app, cx);
    use_model_catalog::effects(app, cx);
    use_update_check::effects(app, cx);
    use_open_ai_model_reconcile::effects(app, cx);
    use_model_selection::effects(app, cx);
    use_provider_route::effects(app, cx);
    use_plan_flow::effects(app, cx);
    use_provider_usage::effects(app, cx);
}

/// Gives the composer the keys when a run ends on the main screen.
fn focus_after_run(app: &mut App) {
    let busy = app.busy();
    let was_busy = std::mem::replace(&mut app.was_busy, busy);
    if was_busy && !busy && *app.state.screen.get() == Screen::Main {
        app.focus(FocusTargetId::Composer);
    }
}

/// What has to happen when the application ends: the last save, and giving up what it holds.
pub fn run_ended(app: &mut App, cx: &mut Cx<App>) {
    use_app_lifecycle_effects::ended(app, cx);
    use_active_conversation::ended(app, cx);
    use_model_catalog::ended(app);
    use_model_selection::ended(app);
    use_provider_route::ended(app, cx);
}
