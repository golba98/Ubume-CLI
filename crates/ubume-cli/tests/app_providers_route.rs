//! Provider picker actions: late answers, navigation, local server probes, diagnostics and
//! launches. Servers are loopback servers; no provider tool or setup command is ever run.

mod app_support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

use app_support::{app, prepared, run_app, write};
use ubume_cli::app::App;
use ubume_cli::app::providers::use_provider_route::{
    LaunchSeams, SetupEnd, handle_provider_action, open_provider_picker, probe_local_backends,
    run_provider_setup, setup_command,
};
use ubume_cli::runtime::event_loop::Application;
use ubume_core::Host;
use ubume_core::models::selection_coordinator::LocalSelectionPhase;
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId, ProviderPickerAction};
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::session::types::{Screen, TimelineEvent};
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_testkit::{LoopbackResponse, LoopbackServer};
use ubume_ui::panels::provider_picker::LocalBackendState;

fn models(ids: &[&str]) -> LoopbackResponse {
    let data: Vec<_> = ids
        .iter()
        .map(|id| ubume_json::json!({"id": id, "object": "model", "state": "loaded"}))
        .collect();
    LoopbackResponse::status(200)
        .header("content-type", "application/json")
        .body(ubume_json::json!({"object": "list", "data": data}).to_string())
}

/// Saves a workspace whose LM Studio is at `url`.
fn point_lm_studio_at(host: &Host, url: &str) {
    let workspace = resolve_workspace_root(host);
    write(
        &get_provider_workspace_config_file(host, &workspace, false),
        &format!(
            r#"{{"activeRoute":{{"providerId":"anthropic","modelId":"opus","backendKind":"claude-code-auth","reasoning":"high"}},"providers":{{"local":{{"baseUrl":"{url}/v1"}}}}}}"#
        ),
    );
}

/// A server that waits for a release signal before answering, and says when asked.
struct Gate {
    server: LoopbackServer,
    arrived: Receiver<()>,
    release: Sender<()>,
}

fn gated(ids: &'static [&'static str]) -> Gate {
    let (arrived_tx, arrived) = channel();
    let (release, release_rx) = channel::<()>();
    let (arrived_tx, release_rx) = (Mutex::new(arrived_tx), Mutex::new(release_rx));
    let server = LoopbackServer::start(move |_| {
        let _ = arrived_tx.lock().expect("lock").send(());
        let _ = release_rx.lock().expect("lock").recv();
        models(ids)
    });
    Gate {
        server,
        arrived,
        release,
    }
}

fn notices(app: &App) -> Vec<(String, String)> {
    app.session
        .drawn_static_events()
        .iter()
        .filter_map(|event| match event {
            TimelineEvent::System(event) => Some((event.title.clone(), event.content.clone())),
            TimelineEvent::Error(event) => {
                Some((format!("error: {}", event.title), event.content.clone()))
            }
            _ => None,
        })
        .collect()
}

fn lm_studio_label(app: &App) -> Option<String> {
    app.state
        .local_backend_statuses
        .latest()
        .lm_studio
        .as_ref()
        .map(|status| status.label.clone())
}

fn lm_studio_state(app: &App) -> Option<LocalBackendState> {
    app.state
        .local_backend_statuses
        .latest()
        .lm_studio
        .as_ref()
        .map(|status| status.state)
}

#[test]
fn cancelling_returns_to_the_chat_and_clears_the_pending_provider() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        app.state
            .pending_route_provider_id
            .set(Some(ProviderId::Google));
        app.state.model_picker_open = true;
        app.state.screen.set(Screen::ProviderPicker);
        handle_provider_action(
            app,
            cx,
            ProviderId::Google,
            ProviderPickerAction::Cancel,
            None,
        );
    });
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert!(app.state.pending_route_provider_id.get().is_none());
    assert!(!app.state.model_picker_open);
}

#[test]
fn diagnostics_for_a_provider_without_any_say_so() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        handle_provider_action(
            app,
            cx,
            ProviderId::Anthropic,
            ProviderPickerAction::RunDiagnostics,
            None,
        );
    });
    assert_eq!(
        notices(&app).last().cloned(),
        Some((
            "error: Provider diagnostics unavailable".to_string(),
            "Diagnostics are not implemented for Anthropic.".to_string()
        ))
    );
}

#[test]
fn a_probe_shows_the_server_state_and_concurrent_probes_share_one_request() {
    let (_sandbox, host) = prepared();
    let gate = gated(&["qwen"]);
    point_lm_studio_at(&host, gate.server.url());
    let mut app = app(&host, &[]);
    let release = gate.release.clone();
    let arrived = gate.arrived;
    run_app(&mut app, move |app, cx| {
        probe_local_backends(app, cx);
        probe_local_backends(app, cx);
        let poster = cx.poster();
        thread::spawn(move || {
            arrived.recv().expect("the server saw a request");
            poster.post(move |app, _| {
                assert_eq!(lm_studio_state(app), Some(LocalBackendState::Checking));
                assert_eq!(lm_studio_label(app).as_deref(), Some("Checking…"));
                release.send(()).expect("released");
            });
        });
    });
    assert_eq!(lm_studio_state(&app), Some(LocalBackendState::Ready));
    // Every address was asked once, not once per probe.
    let mut paths: Vec<String> = gate
        .server
        .requests()
        .iter()
        .map(|request| request.path.clone())
        .collect();
    let asked = paths.len();
    paths.sort();
    paths.dedup();
    assert_eq!(paths.len(), asked, "{paths:?}");
}

#[test]
fn a_probe_for_a_connection_that_changed_does_not_show_its_answer() {
    let (_sandbox, host) = prepared();
    let gate = gated(&["qwen"]);
    point_lm_studio_at(&host, gate.server.url());
    let mut app = app(&host, &[]);
    let release = gate.release.clone();
    let arrived = gate.arrived;
    let other = "http://127.0.0.1:9".to_string();
    run_app(&mut app, move |app, cx| {
        probe_local_backends(app, cx);
        let poster = cx.poster();
        thread::spawn(move || {
            arrived.recv().expect("the server saw a request");
            poster.post(move |app, _| {
                // The user edits the server's address while the check is still running.
                let mut config = app.state.provider_workspace_config.get().clone();
                let local = config
                    .providers
                    .get_or_insert_with(Default::default)
                    .entry(ProviderId::Local)
                    .or_default();
                local.base_url = Some(format!("{other}/v1"));
                app.state.provider_workspace_config.set(config);
                app.commit();
                release.send(()).expect("released");
            });
        });
    });
    // The answer belongs to the old address: the badge keeps saying it is checking.
    assert_eq!(lm_studio_state(&app), Some(LocalBackendState::Checking));
}

#[test]
fn a_selection_cancelled_while_checking_ignores_the_late_answer() {
    let (_sandbox, host) = prepared();
    let gate = gated(&["a", "b"]);
    point_lm_studio_at(&host, gate.server.url());
    let mut app = app(&host, &[]);
    let release = gate.release.clone();
    let arrived = gate.arrived;
    run_app(&mut app, move |app, cx| {
        handle_provider_action(
            app,
            cx,
            ProviderId::Local,
            ProviderPickerAction::UseInUbume,
            Some(LocalBackendId::LmStudio),
        );
        assert!(app.state.model_selection_in_flight);
        let poster = cx.poster();
        thread::spawn(move || {
            arrived.recv().expect("the server saw a request");
            poster.post(move |app, cx| {
                handle_provider_action(
                    app,
                    cx,
                    ProviderId::Google,
                    ProviderPickerAction::Cancel,
                    None,
                );
                release.send(()).expect("released");
            });
        });
    });
    // Two models would have opened the picker had the answer been taken.
    assert!(!app.state.model_picker_open);
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert!(!app.state.model_selection_in_flight);
}

#[test]
fn a_selection_with_several_models_opens_the_picker() {
    let (_sandbox, host) = prepared();
    let server = LoopbackServer::start(|_| models(&["a", "b"]));
    point_lm_studio_at(&host, server.url());
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        handle_provider_action(
            app,
            cx,
            ProviderId::Local,
            ProviderPickerAction::UseInUbume,
            Some(LocalBackendId::LmStudio),
        );
    });
    assert!(app.state.model_picker_open);
    assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
    assert!(!app.state.model_selection_in_flight);
    let phase = app
        .state
        .selection_coordinator
        .candidate
        .as_ref()
        .and_then(|candidate| candidate.local())
        .map(|local| local.phase);
    assert_eq!(phase, Some(LocalSelectionPhase::Picking));
}

#[test]
fn a_selection_whose_connection_changes_fails_without_retrying() {
    let (_sandbox, host) = prepared();
    let gate = gated(&["a", "b"]);
    point_lm_studio_at(&host, gate.server.url());
    let mut app = app(&host, &[]);
    let release = gate.release.clone();
    let arrived = gate.arrived;
    let other = "http://127.0.0.1:9".to_string();
    run_app(&mut app, move |app, cx| {
        handle_provider_action(
            app,
            cx,
            ProviderId::Local,
            ProviderPickerAction::UseInUbume,
            Some(LocalBackendId::LmStudio),
        );
        let poster = cx.poster();
        thread::spawn(move || {
            arrived.recv().expect("the server saw a request");
            poster.post(move |app, _| {
                let mut config = app.state.provider_workspace_config.get().clone();
                let local = config
                    .providers
                    .get_or_insert_with(Default::default)
                    .entry(ProviderId::Local)
                    .or_default();
                local.base_url = Some(format!("{other}/v1"));
                app.state.provider_workspace_config.set(config);
                app.commit();
                release.send(()).expect("released");
            });
        });
    });
    let local = app
        .state
        .selection_coordinator
        .candidate
        .as_ref()
        .and_then(|candidate| candidate.local())
        .expect("a local selection");
    assert_eq!(local.phase, LocalSelectionPhase::Failed);
    assert_eq!(local.retryable, Some(false));
    assert_eq!(
        local.message.as_deref(),
        Some("This backend connection was changed. Press Enter to retry with its new settings.")
    );
    assert!(!app.state.model_selection_in_flight);
    assert!(!app.state.model_picker_open);
}

#[test]
fn a_failed_selection_tries_again_by_itself_after_three_seconds() {
    let (_sandbox, host) = prepared();
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&seen);
    let server = LoopbackServer::start(move |_| {
        if counter.fetch_add(1, Ordering::SeqCst) < 2 {
            LoopbackResponse::text(500, "broken")
        } else {
            models(&["a", "b"])
        }
    });
    point_lm_studio_at(&host, server.url());
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        handle_provider_action(
            app,
            cx,
            ProviderId::Local,
            ProviderPickerAction::UseInUbume,
            Some(LocalBackendId::LmStudio),
        );
    });
    // The first answer failed, the timer ran the check again, and the later one went through.
    assert!(seen.load(Ordering::SeqCst) >= 2);
    assert!(app.state.model_picker_open);
    assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
}

#[test]
fn opening_the_provider_picker_marks_mistral_as_being_checked_then_settles() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        open_provider_picker(app, cx);
        let status = app
            .state
            .provider_diagnostics
            .get("mistral")
            .and_then(|d| d.get("availabilityStatus").cloned());
        assert!(status.is_some());
    });
    assert_eq!(*app.state.screen.get(), Screen::ProviderPicker);
    let record = app
        .state
        .provider_diagnostics
        .get("mistral")
        .expect("diagnostics");
    assert!(record.contains_key("resolvedCommand"));
    assert!(record.contains_key("availabilityStatus"));
}

#[test]
fn setup_for_a_provider_without_an_install_plan_is_none() {
    let (_sandbox, host) = prepared();
    let app = app(&host, &[]);
    assert!(setup_command(&app, ProviderId::Local).is_none());
}

#[test]
fn a_setup_that_exits_non_zero_is_reported_and_never_run_for_real() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let ran = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&ran);
    let folders = Arc::new(Mutex::new(Vec::new()));
    let cwds = Arc::clone(&folders);
    app.hooks.provider_route.seams = LaunchSeams {
        setup: Some(Arc::new(move |setup, cwd| {
            cwds.lock().expect("lock").push(cwd.to_string());
            log.lock().expect("lock").push(setup.command.clone());
            SetupEnd::Exited(Some(3))
        })),
        ..LaunchSeams::default()
    };
    let provider = [
        ProviderId::Openai,
        ProviderId::Anthropic,
        ProviderId::Google,
    ]
    .into_iter()
    .find(|provider| setup_command(&app, *provider).is_some());
    let provider = provider.expect("a provider with an install plan");
    run_app(&mut app, move |app, cx| {
        run_provider_setup(app, cx, provider)
    });
    // The terminal is lent only on a real terminal; either the seam ran or lending failed
    // and was reported. Nothing else may have run.
    let ran = ran.lock().expect("lock").len();
    // The helper runs from the temporary folder, never from the workspace.
    let temp = ubume_core::terminal::external_editor::temp_dir(&app.services.host);
    assert_eq!(*folders.lock().expect("lock"), vec![temp; ran]);
    let events = notices(&app);
    assert!(
        ran == 1
            && events
                .iter()
                .any(|(title, content)| title.ends_with("setup failed")
                    && content == "The setup process exited with code 3.")
            || events
                .iter()
                .any(|(title, _)| title == "Provider setup failed"),
        "{events:?}"
    );
}

#[test]
fn a_selection_with_one_loaded_model_activates_it() {
    let (_sandbox, host) = prepared();
    let server = LoopbackServer::start(|_| models(&["only"]));
    point_lm_studio_at(&host, server.url());
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        handle_provider_action(
            app,
            cx,
            ProviderId::Local,
            ProviderPickerAction::UseInUbume,
            Some(LocalBackendId::LmStudio),
        );
    });
    assert_eq!(*app.state.screen.get(), Screen::Main);
}

#[test]
fn using_a_provider_with_an_unusable_saved_model_opens_its_picker() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        handle_provider_action(
            app,
            cx,
            ProviderId::Anthropic,
            ProviderPickerAction::SelectModel,
            None,
        );
    });
    assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
}
