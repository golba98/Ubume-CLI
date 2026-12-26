//! What the application starts from: the files it reads once, and which of them wins.

mod app_support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use app_support::{app, prepared, run_app, write};
use ubume_cli::app::{App, Notice};
use ubume_cli::runtime::event_loop::{Application, Exit};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::ProviderRoute;
use ubume_core::session::types::TimelineEvent;
use ubume_core::version::update_check::{UpdateStatus, get_update_check_cache_file_path};

/// Every file below `root` with its contents.
fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(root).expect("a readable folder").flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            let text = fs::read(&path).expect("a readable file");
            found.insert(path.to_string_lossy().into_owned(), text);
        }
    }
    found
}

#[test]
fn the_saved_choices_are_the_first_state_and_starting_writes_nothing() {
    let (sandbox, mut host) = prepared();
    host.env.remove("UBUME_CHANNEL");
    let before = files(sandbox.root());
    let app = app(&host, &[]);
    let state = &app.state;
    assert_eq!(state.theme_selection.get().displayed(), "custom");
    assert_eq!(
        state.custom_theme.get(),
        &Some(ubume_json::json!({ "accent": "#112233" }))
    );
    let chosen = state.session_runtime_override.get();
    assert_eq!(chosen.model.as_deref(), Some("opus"));
    let level = app.derived.active_route.reasoning.as_deref();
    assert_eq!(level, Some("high"));
    let route = state.provider_workspace_config.get().active_route.as_ref();
    assert_eq!(
        route.map(|route| route.provider_id),
        Some(ProviderId::Anthropic)
    );
    let update = state.update_check_result.get().as_ref().expect("an update");
    assert_eq!(update.status, UpdateStatus::UpdateAvailable);
    assert_eq!(update.latest_version.as_deref(), Some("0.2.0"));
    assert_eq!(files(sandbox.root()), before);
}

#[test]
fn a_model_given_on_the_command_line_wins_over_the_saved_route() {
    let (_sandbox, host) = prepared();
    let app = app(&host, &["--model", "sonnet"]);
    let chosen = app.state.session_runtime_override.get();
    assert_eq!(chosen.model.as_deref(), Some("sonnet"));
    // The saved level was picked for the saved model.
    assert_eq!(app.derived.active_route.reasoning, None);
}

#[test]
fn an_update_found_by_another_version_is_not_shown() {
    let (_sandbox, host) = prepared();
    write(
        &get_update_check_cache_file_path(&host),
        r#"{"lastChecked":5,"currentVersion":"0.1.17","latestVersion":"0.1.18","updateAvailable":true}"#,
    );
    let app = app(&host, &[]);
    assert_eq!(app.state.update_check_result.get(), &None);
}

#[test]
fn the_next_prompt_goes_where_the_latest_choice_says() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &["--model", "sonnet"]);
    assert_eq!(app.derived.active_route.provider_id, ProviderId::Anthropic);
    assert_eq!(app.derived.active_route.model_id, "sonnet");
    assert!(!app.commit(), "nothing changed since the start");

    // Confirming a model ends the command line's say, without any other change.
    let route = app.derived.active_route.clone();
    let connection = app.derived.route_models.connection.clone();
    let coordinator = &mut app.state.selection_coordinator;
    let choice = coordinator.begin(route, &connection);
    assert!(coordinator.commit(&choice));
    assert!(app.commit());
    assert_eq!(app.derived.active_route.model_id, "opus");

    // A resumed conversation brings its own route; a handler sees it once it is drawn.
    let resumed = ProviderRoute {
        model_id: "haiku".to_string(),
        ..app.derived.active_route.clone()
    };
    app.state
        .conversation_route_override
        .set(Some(resumed.clone()));
    assert_eq!(app.derived.active_route.model_id, "opus");
    assert!(app.commit());
    assert_eq!(app.derived.active_route, resumed);
}

#[test]
fn the_provider_list_reads_what_was_recorded_once_it_is_announced() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let reason = |app: &App| {
        app.derived
            .active_provider()
            .and_then(|provider| provider.route_unavailable_reason.clone())
    };
    let before = reason(&app);
    app.state
        .provider_route_errors
        .insert("anthropic".to_string(), "Sign in first.".to_string());
    app.state.verbose_mode.set(true);
    assert!(app.commit());
    assert_eq!(reason(&app), before);
    app.state.registry_nonce.update(|nonce| nonce + 1);
    assert!(app.commit());
    assert_eq!(reason(&app).as_deref(), Some("Sign in first."));
}

#[test]
fn the_whole_application_starts_and_goes_quiet() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let exit = run_app(&mut app, |app, _| {
        app.append_event(Notice::System, "A \u{1b}[31mtitle", "Text\twith a tab");
    });
    assert_eq!(exit, Exit::Idle);
    let Some(TimelineEvent::System(event)) = app.session.drawn_static_events().last() else {
        panic!("a notice");
    };
    assert_eq!(
        (event.title.as_str(), event.content.as_str()),
        ("A title", "Text  with a tab")
    );
}
