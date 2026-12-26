//! Saving routes and provider defaults, and changing the configuration of a session.

mod app_support;

use app_support::{app, prepared, saved_config};
use ubume_cli::app::App;
use ubume_cli::app::providers::use_active_provider_route::mark_provider_availability;
use ubume_cli::app::settings::use_runtime_settings::{
    persist_active_route, persist_model_reasoning, update_provider_workspace_config,
    update_runtime_config,
};
use ubume_cli::runtime::event_loop::Application;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_launcher::workspace_config::saved_model_reasoning;
use ubume_core::provider_runtime::types::{
    DiagnosticValue, ProviderBackendKind, RuntimeAvailability,
};
use ubume_core::session::types::TimelineEvent;

/// The level saved for a Google model.
fn level_of(config: &ProviderWorkspaceConfig, model: &str) -> Option<String> {
    saved_model_reasoning(config, ProviderId::Google, model, None)
}

#[test]
fn writes_before_a_frame_build_on_each_other() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let google = ProviderId::Google;
    assert!(persist_model_reasoning(
        &mut app, google, "working", None, "low"
    ));
    let claude = Some(ProviderBackendKind::ClaudeCodeAuth);
    assert!(persist_active_route(
        &mut app,
        ProviderId::Anthropic,
        "claude-new",
        "",
        claude,
        None
    ));
    // The frame on screen still shows the old route; the file and the next frame do not.
    assert_eq!(app.derived.active_route.model_id, "opus");
    app.commit();
    assert_eq!(app.derived.active_route.model_id, "claude-new");
    for config in [
        app.state.provider_workspace_config.get(),
        &saved_config(&host),
    ] {
        assert_eq!(level_of(config, "working").as_deref(), Some("low"));
        let route = config.active_route.as_ref().expect("a route");
        assert_eq!(route.model_id, "claude-new");
    }

    update_provider_workspace_config(&mut app, |latest| {
        let mut providers = latest.providers.clone().unwrap_or_default();
        providers.insert(
            ProviderId::Local,
            ProviderWorkspaceOverride {
                local_backend: Some(LocalBackendId::Unsloth),
                ..ProviderWorkspaceOverride::default()
            },
        );
        ProviderWorkspaceConfig {
            providers: Some(providers),
            ..latest.clone()
        }
    })
    .expect("saved");
    let saved = saved_config(&host);
    assert_eq!(level_of(&saved, "working").as_deref(), Some("low"));
    let local = &saved.providers.expect("providers")[&ProviderId::Local];
    assert_eq!(local.local_backend, Some(LocalBackendId::Unsloth));
}

#[test]
fn a_route_that_cannot_be_saved_is_reported_and_changes_nothing() {
    let (sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let data = sandbox.root().join("data");
    std::fs::remove_dir_all(&data).expect("removed");
    std::fs::write(&data, "a file where the folder should be").expect("written");
    let saved = persist_active_route(&mut app, ProviderId::Google, "other", "", None, None);
    assert!(!saved);
    let google = ProviderId::Google;
    assert!(!persist_model_reasoning(
        &mut app, google, "other", None, "low"
    ));
    app.commit();
    assert_eq!(app.derived.active_route.model_id, "opus");
    let config = app.state.provider_workspace_config.get();
    assert_eq!(level_of(config, "other"), None);
    assert_eq!(
        error_titles(&app),
        ["Route save failed", "Reasoning save failed"]
    );
}

fn error_titles(app: &App) -> Vec<&str> {
    let events = app.session.latest().static_events.iter();
    events
        .filter_map(|event| match event {
            TimelineEvent::Error(error) => Some(error.title.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn changes_to_the_configuration_add_up_before_they_are_drawn() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    update_runtime_config(&mut app, |runtime| runtime.plan_mode = true);
    update_runtime_config(&mut app, |runtime| runtime.model = "other".to_string());
    assert!(!app.derived.runtime().plan_mode);
    app.commit();
    assert!(app.derived.runtime().plan_mode);
    assert_eq!(app.derived.runtime().model, "other");
    // The level belongs to the route, which these changes leave alone.
    assert_eq!(app.derived.runtime().reasoning_level, "high");
    // Back to what the files say: nothing is left of it in the session.
    update_runtime_config(&mut app, |runtime| runtime.plan_mode = false);
    let left = app.state.session_runtime_override.latest();
    assert_eq!(left.plan_mode, None);
}

#[test]
fn a_provider_keeps_the_model_named_in_its_record() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let model = |app: &App, provider: &str| {
        app.state.provider_diagnostics[provider]["selectedModel"].clone()
    };
    let ready = RuntimeAvailability::Available;
    mark_provider_availability(&mut app, ProviderId::Anthropic, ready, "test");
    assert_eq!(
        model(&app, "anthropic"),
        DiagnosticValue::Text("opus".into())
    );
    mark_provider_availability(&mut app, ProviderId::Google, ready, "test");
    assert_eq!(model(&app, "google"), DiagnosticValue::Null);
    let record = &mut app.state.provider_diagnostics["anthropic"];
    record.insert(
        "selectedModel".into(),
        DiagnosticValue::Text(" sonnet ".into()),
    );
    mark_provider_availability(&mut app, ProviderId::Anthropic, ready, "test");
    assert_eq!(
        model(&app, "anthropic"),
        DiagnosticValue::Text("sonnet".into())
    );
    assert_eq!(*app.state.registry_nonce.latest(), 3);
}
