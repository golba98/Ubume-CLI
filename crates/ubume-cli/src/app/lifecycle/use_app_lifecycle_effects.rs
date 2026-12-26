//! Port of `src/app/lifecycle/useAppLifecycleEffects.ts`: the effects of the application that
//! are about neither focus nor drawing.
//!
//! - The preferences are saved to `~/.ubume-settings.json` whenever one changes, and once when
//!   the application starts. A run with a provider override (an embedded or test run) never
//!   writes the user's settings.
//! - When the application ends, the cleanup of the run under way runs, the local harness is
//!   shut down without waiting for it, and the timers of the theme preview and its notice stop.
//!
//! The reference also copies the reloaded configuration into `baseRuntimeConfigRef`; here every
//! change of the session's configuration reads the latest base configuration directly, so
//! there is nothing to copy.

use crate::app::App;
use crate::app::settings::use_settings::{UiPreferences, build_settings_payload};
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;

/// What the save effect depends on: the version of each preference, and the committed theme.
#[derive(Debug, Clone, PartialEq)]
struct SaveDependencies {
    versions: [u64; 9],
    committed_theme: String,
    provider_override: bool,
}

/// What only this module remembers: what its effects last ran for.
#[derive(Default)]
pub struct AppLifecycleHook {
    save: Effect<SaveDependencies>,
}

impl AppLifecycleHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, _cx: &mut Cx<App>) {
    save_preferences_effect(app);
}

fn save_preferences_effect(app: &mut App) {
    let state = &app.state;
    let dependencies = SaveDependencies {
        versions: [
            state.auth_preference.version(),
            state.custom_theme.version(),
            state.show_busy_loader.version(),
            state.startup_animation.version(),
            state.startup_header_middle_line.version(),
            state.startup_logo_rendering.version(),
            state.startup_logo_style.version(),
            state.terminal_title_mode.version(),
            state.workspace_display_mode.version(),
        ],
        committed_theme: state.theme_selection.get().committed_theme.clone(),
        provider_override: app.services.provider_override.is_some(),
    };
    if !app.hooks.app_lifecycle_effects.save.due(dependencies) {
        return;
    }
    if app.services.provider_override.is_some() {
        return;
    }
    let state = &app.state;
    let preferences = UiPreferences {
        theme: state.theme_selection.get().committed_theme.clone(),
        workspace_display_mode: *state.workspace_display_mode.get(),
        terminal_title_mode: *state.terminal_title_mode.get(),
        show_busy_loader: *state.show_busy_loader.get(),
        custom_theme: state.custom_theme.get().clone(),
        startup_logo_style: *state.startup_logo_style.get(),
        startup_animation: *state.startup_animation.get(),
        startup_header_middle_line: Some(*state.startup_header_middle_line.get()),
        startup_logo_rendering: Some(*state.startup_logo_rendering.get()),
    };
    let payload = build_settings_payload(
        &state.settings,
        &preferences,
        *state.auth_preference.get(),
        &state.settings.header,
    );
    let host = std::sync::Arc::clone(&app.services.host);
    app.state.settings_store.save_settings(&host, &payload);
}

/// What has to happen when the application ends, however it ends: the run under way is
/// cleaned up, the local harness is shut down without waiting for it, and the timers of the
/// theme preview and its notice are stopped.
pub fn ended(app: &mut App, cx: &mut Cx<App>) {
    super::use_app_debug_tracing::ended(app);
    super::use_update_check::ended(app, cx);
    if let Some(cleanup) = app.state.cleanup.take() {
        cleanup(app, cx);
    }
    let harness = std::sync::Arc::clone(app.services.registry.local_harness());
    if harness.is_local_harness_runtime_requested() {
        // Shutting down waits for the harness to exit; the application does not.
        let _ = std::thread::Builder::new()
            .name("ubume-harness-shutdown".to_string())
            .spawn(move || harness.shutdown_local_harness());
    }
    cx.clear_timer_in(&mut app.state.theme_preview_timer);
    cx.clear_timer_in(&mut app.state.theme_notice_timer);
}
