//! The model catalog, reconcile and metadata hooks: shared requests, errors kept per provider,
//! a model that disappears from the verified catalog, and the context length of the active model.

mod app_models;
mod app_support;

use std::sync::atomic::Ordering;

use app_models::{FakeRuntime, contents, model, notices, ready};
use app_support::{app, host, prepared, run_app, saved_config, write};
use ubume_cli::app::models::use_model_catalog::{
    ensure_provider_models, refresh_model_capabilities,
};
use ubume_cli::app::models::use_open_ai_model_reconcile::unavailable_configured_model_message;
use ubume_cli::runtime::event_loop::Application;
use ubume_core::models::codex_model_capabilities::ModelCapabilityStatus;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::provider_runtime::types::ProviderBackendKind;
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_testkit::IsolatedEnv;

const CLAUDE: ProviderBackendKind = ProviderBackendKind::ClaudeCodeAuth;
const OPENAI: ProviderBackendKind = ProviderBackendKind::CodexCliAuth;

#[test]
fn two_requests_for_the_same_models_share_one_refresh_and_a_forced_one_is_not_swallowed() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let anthropic = FakeRuntime::new(
        ProviderId::Anthropic,
        CLAUDE,
        vec![model("opus"), model("sonnet")],
        |_| Ok(ready(ProviderId::Anthropic, CLAUDE)),
    );
    anthropic.install(&app.services.registry);
    app.commit();
    let google = FakeRuntime::new(
        ProviderId::Google,
        ProviderBackendKind::AntigravityCliAuth,
        vec![model("working")],
        |_| {
            Ok(ready(
                ProviderId::Google,
                ProviderBackendKind::AntigravityCliAuth,
            ))
        },
    );
    google.install(&app.services.registry);
    run_app(&mut app, |app, cx| {
        ensure_provider_models(app, cx, ProviderId::Google, false);
        ensure_provider_models(app, cx, ProviderId::Google, false);
    });
    assert_eq!(google.refreshes.load(Ordering::SeqCst), 1);
    run_app(&mut app, |app, cx| {
        ensure_provider_models(app, cx, ProviderId::Google, true);
    });
    assert_eq!(google.refreshes.load(Ordering::SeqCst), 2);
    assert_eq!(
        app.state
            .provider_model_loading
            .get()
            .get(&ProviderId::Google)
            .copied(),
        Some(false)
    );
}

#[test]
fn a_failed_refresh_is_kept_for_its_provider_only_and_cleared_by_the_next_good_one() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let google = FakeRuntime::new(
        ProviderId::Google,
        ProviderBackendKind::AntigravityCliAuth,
        vec![model("working")],
        |_| {
            Ok(ready(
                ProviderId::Google,
                ProviderBackendKind::AntigravityCliAuth,
            ))
        },
    );
    *google.refresh_failure.lock().expect("failure") = Some("Antigravity is down.".to_string());
    google.install(&app.services.registry);
    app.commit();
    run_app(&mut app, |app, cx| {
        ensure_provider_models(app, cx, ProviderId::Google, true);
    });
    let errors = app.state.provider_model_errors.get();
    assert_eq!(
        errors.get(&ProviderId::Google).map(String::as_str),
        Some("Model discovery failed; cached models are unverified.")
    );
    assert!(
        errors
            .keys()
            .all(|id| [ProviderId::Google, ProviderId::Anthropic].contains(id))
    );
    *google.refresh_failure.lock().expect("failure") = None;
    run_app(&mut app, |app, cx| {
        ensure_provider_models(app, cx, ProviderId::Google, true);
    });
    assert!(
        !app.state
            .provider_model_errors
            .get()
            .contains_key(&ProviderId::Google)
    );
}

/// A home whose saved route is OpenAI's `gpt-gone`.
fn open_ai_home() -> (IsolatedEnv, ubume_core::Host) {
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let workspace = resolve_workspace_root(&host);
    write(
        &get_provider_workspace_config_file(&host, &workspace, false),
        r#"{"activeRoute":{"providerId":"openai","modelId":"gpt-gone","backendKind":"codex-cli-auth","reasoning":"high"}}"#,
    );
    (sandbox, host)
}

#[test]
fn a_saved_model_missing_from_the_verified_catalog_blocks_the_route_once() {
    let (_sandbox, host) = open_ai_home();
    let mut app = app(&host, &[]);
    let openai = FakeRuntime::new(
        ProviderId::Openai,
        OPENAI,
        vec![model("gpt-5"), model("gpt-5-mini")],
        |_| Ok(ready(ProviderId::Openai, OPENAI)),
    );
    openai.install(&app.services.registry);
    app.commit();
    run_app(&mut app, |app, cx| {
        refresh_model_capabilities(app, cx, true, false);
    });
    let capabilities = app
        .state
        .model_capabilities
        .get()
        .as_ref()
        .expect("capabilities");
    assert_eq!(capabilities.status, ModelCapabilityStatus::Ready);
    let message = unavailable_configured_model_message("gpt-gone");
    assert_eq!(
        app.state.route_choice_required.as_deref(),
        Some(message.as_str())
    );
    run_app(&mut app, |app, cx| {
        refresh_model_capabilities(app, cx, true, false);
    });
    let seen: Vec<_> = contents(&app, "error")
        .into_iter()
        .filter(|text| *text == message)
        .collect();
    assert_eq!(seen.len(), 1, "{:?}", notices(&app));
    assert_eq!(
        saved_config(&host).active_route.map(|route| route.model_id),
        Some("gpt-gone".to_string())
    );
}

#[test]
fn a_saved_model_in_the_verified_catalog_leaves_the_route_open() {
    let (_sandbox, host) = open_ai_home();
    let mut app = app(&host, &[]);
    let openai = FakeRuntime::new(
        ProviderId::Openai,
        OPENAI,
        vec![model("gpt-gone"), model("gpt-5")],
        |_| Ok(ready(ProviderId::Openai, OPENAI)),
    );
    openai.install(&app.services.registry);
    app.commit();
    run_app(&mut app, |app, cx| {
        refresh_model_capabilities(app, cx, true, false);
    });
    assert_eq!(app.state.route_choice_required, None);
    assert!(contents(&app, "error").is_empty());
}
