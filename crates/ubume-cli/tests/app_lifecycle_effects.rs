//! The effects of the application's life: the save at startup, the run with a provider
//! override that never writes the user's settings, and what ending the application does.

mod app_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use app_support::{app_with_provider, host, run_app};
use ubume_cli::app::App;
use ubume_cli::app::lifecycle::use_app_lifecycle_effects::ended;
use ubume_core::cancel::CancelToken;
use ubume_core::providers::types::{
    BackendAuthState, BackendProvider, BackendRunOptions, SharedRunHandlers,
};
use ubume_testkit::IsolatedEnv;

/// A provider that is never asked to run.
struct Quiet;

impl BackendProvider for Quiet {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Quiet".to_string()
    }
    fn description(&self) -> String {
        String::new()
    }
    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
    }
    fn auth_label(&self) -> String {
        String::new()
    }
    fn status_message(&self) -> String {
        String::new()
    }
    fn supports_models(&self, _model: &str) -> bool {
        true
    }
    fn run(&self, _: &str, _: BackendRunOptions, _: SharedRunHandlers) -> Option<CancelToken> {
        None
    }
}

fn app_with(sandbox: &IsolatedEnv, provider: Option<Arc<dyn BackendProvider>>) -> (App, String) {
    let host = host(sandbox);
    let file = format!("{}/.ubume-settings.json", host.home);
    let app = app_with_provider(&host, provider);
    (app, file)
}

#[test]
fn the_first_run_saves_the_preferences() {
    let sandbox = IsolatedEnv::new();
    let (mut app, file) = app_with(&sandbox, None);
    let _ = std::fs::remove_file(&file);
    run_app(&mut app, |_, _| {});
    let text = std::fs::read_to_string(&file).expect("saved at startup");
    assert!(text.contains("\"ui\""), "{text}");
}

#[test]
fn a_provider_override_never_writes_the_users_settings() {
    let sandbox = IsolatedEnv::new();
    let (mut app, file) = app_with(&sandbox, Some(Arc::new(Quiet)));
    let _ = std::fs::remove_file(&file);
    run_app(&mut app, |app, _| {
        app.state.show_busy_loader.update(|value| !value);
    });
    assert!(!std::path::Path::new(&file).exists());
}

#[test]
fn ending_runs_the_cleanup_and_stops_the_timers() {
    let sandbox = IsolatedEnv::new();
    let (mut app, _) = app_with(&sandbox, None);
    let cleaned = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&cleaned);
    run_app(&mut app, move |app, cx| {
        app.state.cleanup = Some(Box::new(move |_, _| {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        app.state.theme_preview_timer = Some(cx.set_timeout(Duration::from_secs(60), |app, _| {
            app.state
                .theme_notice
                .set(Some("preview fired".to_string()));
        }));
        app.state.theme_notice_timer = Some(cx.set_timeout(Duration::from_secs(60), |app, _| {
            app.state.theme_notice.set(Some("notice fired".to_string()));
        }));
        ended(app, cx);
        assert!(app.state.theme_preview_timer.is_none());
        assert!(app.state.theme_notice_timer.is_none());
        assert!(app.state.cleanup.is_none());
    });
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert_eq!(app.state.theme_notice.get(), &None);
}
