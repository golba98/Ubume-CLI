//! Choosing a model on a local server: a probe that finishes late, and a second choice inside
//! the same server transaction. The `localBackendSelection` case of the reference, and the
//! ways a local selection ends that the other providers' do not have.

mod app_models;
mod app_support;

use std::sync::{Arc, Mutex};

use app_models::{
    FakeRuntime, Gate, contents, model, notices, open_gate_after_changes, ready, refused,
};
use app_support::{app, host, run_app, saved_config, write};
use ubume_cli::app::App;
use ubume_cli::app::models::use_model_selection::set_model_and_reasoning_with_notice;
use ubume_cli::runtime::event_loop::Application;
use ubume_core::Host;
use ubume_core::models::model_catalog::provider_connection_key;
use ubume_core::models::selection_coordinator::{LocalSelectionChanges, LocalSelectionPhase};
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_launcher::workspace_config::{
    get_provider_workspace_config_file, set_local_backend_preference,
};
use ubume_core::provider_runtime::types::{
    DiagnosticValue, Diagnostics, ProviderBackendKind, ProviderRouteValidationRequest,
};
use ubume_core::session::types::Screen;
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_testkit::IsolatedEnv;

const LOCAL: ProviderBackendKind = ProviderBackendKind::LocalOpenaiCompatible;

/// The workspace file of the reference's fixture: LM Studio is saved, and Unsloth has an
/// address of its own.
const SAVED: &str = r#"{
  "activeRoute": {"providerId":"local","modelId":"lm-only","backendKind":"local-openai-compatible","localBackend":"lm-studio"},
  "providers": {"local": {"localBackend":"lm-studio","baseUrl":"http://lm/v1","backends":{"unsloth":{"baseUrl":"http://unsloth/v1"}}}}
}"#;

fn local_app() -> (IsolatedEnv, Host, App) {
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let workspace = resolve_workspace_root(&host);
    write(
        &get_provider_workspace_config_file(&host, &workspace, false),
        SAVED,
    );
    let app = app(&host, &[]);
    (sandbox, host, app)
}

fn saved_route(host: &Host) -> (String, Option<LocalBackendId>) {
    let route = saved_config(host).active_route.expect("a route");
    (route.model_id, route.local_backend)
}

#[test]
fn a_probe_that_finishes_late_selects_using_the_settings_of_the_server_it_names() {
    let (_sandbox, host, mut app) = local_app();
    let received: Arc<Mutex<Vec<ProviderRouteValidationRequest>>> = Arc::default();
    let gate = Gate::new();
    let seen = Arc::clone(&received);
    let slow = Arc::clone(&gate);
    let local = FakeRuntime::new(
        ProviderId::Local,
        LOCAL,
        ["lm-only", "unsloth-only", "first-pending", "second-choice"]
            .map(model)
            .to_vec(),
        move |request| {
            seen.lock().expect("seen").push(request.clone());
            if request.route.model_id == "first-pending" {
                slow.pass();
            }
            let mut result = ready(ProviderId::Local, LOCAL);
            if request.route.model_id != "unsloth-only" {
                let mut diagnostics = Diagnostics::new();
                diagnostics.insert(
                    "selectedModel".into(),
                    DiagnosticValue::Text("server-active-model".into()),
                );
                result.diagnostics = Some(diagnostics);
            }
            Ok(result)
        },
    );
    local.install(&app.services.registry);
    app.commit();

    // The saved server changes in the settings, then the probe answers.
    run_app(&mut app, |app, cx| {
        let preferred = set_local_backend_preference(
            app.state.provider_workspace_config.latest(),
            LocalBackendId::Unsloth,
        );
        app.state.provider_workspace_config.set(preferred);
        cx.next_turn(|app, cx| {
            set_model_and_reasoning_with_notice(
                app,
                cx,
                "unsloth-only",
                "",
                Some(ProviderId::Local),
                Some(LocalBackendId::Unsloth),
            );
        });
    });
    {
        let seen = received.lock().expect("seen");
        assert_eq!(seen.len(), 1);
        let config = seen[0].provider_config.as_ref().expect("local settings");
        assert_eq!(config.local_backend, Some(LocalBackendId::Unsloth));
        assert_eq!(config.base_url.as_deref(), Some("http://unsloth/v1"));
    }
    assert_eq!(
        saved_route(&host),
        ("unsloth-only".to_string(), Some(LocalBackendId::Unsloth))
    );
    assert!(!app.state.model_picker_open);
    assert!(
        !contents(&app, "error")
            .iter()
            .any(|message| message.contains("changed")),
        "{:?}",
        notices(&app)
    );

    // A second choice inside the same server transaction overtakes the first. The first
    // answer arrives after the second selection has committed and ended.
    open_gate_after_changes(&mut app, &gate, 2);
    run_app(&mut app, |app, cx| {
        for model in ["first-pending", "second-choice"] {
            set_model_and_reasoning_with_notice(
                app,
                cx,
                model,
                "",
                Some(ProviderId::Local),
                Some(LocalBackendId::Unsloth),
            );
        }
    });
    assert_eq!(
        saved_route(&host),
        ("second-choice".to_string(), Some(LocalBackendId::Unsloth)),
        "an older validation within the same backend transaction cannot commit"
    );
    assert_eq!(app.derived.runtime().model, "second-choice");
    assert_eq!(
        app.state.provider_diagnostics["local"]["selectedModel"],
        DiagnosticValue::Text("second-choice".into())
    );
    assert!(contents(&app, "error").is_empty());
    assert!(app.state.selection_coordinator.candidate.is_none());
    assert!(!app.state.model_selection_in_flight);
}

#[test]
fn a_local_selection_that_fails_keeps_its_transaction_open_for_the_picker() {
    let (_sandbox, host, mut app) = local_app();
    let local = FakeRuntime::new(ProviderId::Local, LOCAL, vec![model("lm-only")], |_| {
        Ok(refused(
            ProviderId::Local,
            LOCAL,
            "Please log in to the server.",
        ))
    });
    local.install(&app.services.registry);
    app.commit();
    run_app(&mut app, |app, cx| {
        set_model_and_reasoning_with_notice(
            app,
            cx,
            "lm-only",
            "",
            Some(ProviderId::Local),
            Some(LocalBackendId::Unsloth),
        );
    });
    let titles: Vec<String> = notices(&app).into_iter().map(|notice| notice.1).collect();
    assert_eq!(titles, ["Unsloth selection failed"]);
    assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
    assert!(app.state.model_picker_open);
    // The transaction stays so the picker can show why, and offer a retry.
    let candidate = app
        .state
        .selection_coordinator
        .candidate
        .clone()
        .expect("the transaction stays");
    let local = candidate.local().expect("a local selection");
    assert_eq!(local.phase, LocalSelectionPhase::Failed);
    assert_eq!(
        local.message.as_deref(),
        Some("Please log in to the server.")
    );
    assert_eq!(saved_route(&host).0, "lm-only");
    assert_eq!(
        saved_config(&host).providers.expect("providers")[&ProviderId::Local].local_backend,
        Some(LocalBackendId::LmStudio)
    );
    assert!(app.state.provider_route_errors.contains_key("local"));
}

#[test]
fn a_server_check_made_moments_ago_is_not_repeated() {
    let (_sandbox, host, mut app) = local_app();
    let local = FakeRuntime::new(
        ProviderId::Local,
        LOCAL,
        vec![model("lm-only"), model("loaded")],
        |_| Err("the server was asked again".to_string()),
    );
    local.install(&app.services.registry);
    app.commit();
    let host_for_key = host.clone();
    run_app(&mut app, move |app, cx| {
        let host = &host_for_key;
        let config = app
            .state
            .provider_workspace_config
            .get()
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&ProviderId::Local))
            .cloned()
            .expect("local settings");
        let now = app.services.clock.now_ms();
        let transition = app.state.selection_coordinator.begin_local(
            LocalBackendId::LmStudio,
            &provider_connection_key(
                host,
                ProviderId::Local,
                &app.services.workspace_root,
                app.state.provider_workspace_config.get(),
                Some(LocalBackendId::LmStudio),
            ),
            &config,
        );
        let mut found = app_models::discovery(ProviderId::Local, LOCAL, vec![model("loaded")]);
        found.local_backend = Some(LocalBackendId::LmStudio);
        app.state.selection_coordinator.update_local(
            &transition,
            LocalSelectionChanges {
                discovery: Some(Some(found)),
                validation: Some(Some(ready(ProviderId::Local, LOCAL))),
                checked_at: Some(Some(now)),
                phase: Some(LocalSelectionPhase::Picking),
                ..LocalSelectionChanges::default()
            },
        );
        set_model_and_reasoning_with_notice(app, cx, "loaded", "", Some(ProviderId::Local), None);
    });
    assert!(local.validations.lock().expect("seen").is_empty());
    assert_eq!(saved_route(&host).0, "loaded");
    assert_eq!(app.derived.runtime().model, "loaded");
    assert!(contents(&app, "error").is_empty());
}

#[test]
fn saving_a_local_route_keeps_the_provider_config_it_was_saved_with() {
    let (_sandbox, host, mut app) = local_app();
    let local = FakeRuntime::new(ProviderId::Local, LOCAL, vec![model("lm-only")], |_| {
        Ok(ready(ProviderId::Local, LOCAL))
    });
    local.install(&app.services.registry);
    app.commit();
    run_app(&mut app, |app, cx| {
        set_model_and_reasoning_with_notice(app, cx, "lm-only", "", Some(ProviderId::Local), None);
    });
    let config: ProviderWorkspaceConfig = saved_config(&host);
    let local = &config.providers.expect("providers")[&ProviderId::Local];
    assert_eq!(local.base_url.as_deref(), Some("http://lm/v1"));
    assert_eq!(local.current_model.as_deref(), Some("lm-only"));
}
