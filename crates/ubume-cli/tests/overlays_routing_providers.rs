//! The provider picker and the provider setup prompt: what each key does in the application,
//! worked out from `OverlayPanels.tsx` and `useProviderRoute.ts`.

mod app_models;
mod app_overlays;
mod app_support;
mod overlays_routing;

use std::sync::{Arc, Mutex};

use app_overlays::{Step, call, notices};
use overlays_routing::{DOWN, ENTER, ESC, Setup, check, key_step, keys, run, settle, shown};
use ubume_cli::app::providers::use_provider_route::{
    LaunchSeams, SetupEnd, handle_provider_action, open_provider_picker,
};
use ubume_core::models::selection_coordinator::{LocalSelectionChanges, LocalSelectionPhase};
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderId, ProviderPickerAction, ProviderWorkspaceOverride,
};
use ubume_core::session::types::Screen;
use ubume_ui::panels::provider_picker::{
    LocalBackendState, LocalBackendStatus, LocalBackendStatuses,
};

fn open() -> Step {
    call(open_provider_picker)
}

fn to_local_list() -> Vec<Step> {
    // OpenAI, Anthropic, Google, Mistral, Codexa Native, Local.
    let mut steps = keys(&[DOWN, DOWN, DOWN, DOWN, DOWN, ENTER]);
    steps.splice(0..0, settle(3));
    steps
}

#[test]
fn escape_closes_the_provider_picker_in_the_references_order() {
    let mut steps = vec![open()];
    steps.extend(settle(3));
    let before = Arc::new(Mutex::new(0));
    let (taken, read) = (Arc::clone(&before), Arc::clone(&before));
    steps.push(call(move |app, _| {
        *taken.lock().expect("lock") = app.state.selection_coordinator.navigation_token();
        app.state.model_picker_open = true;
        app.state
            .pending_route_provider_id
            .set(Some(ProviderId::Google));
        app.state.model_selection_in_flight = true;
    }));
    steps.extend(keys(&[ESC]));
    steps.extend(settle(3));
    let (ran, _held) = run(&Setup::claude(), steps);
    let app = &ran.app;
    assert_eq!(ran.screen, Screen::Main);
    assert!(!app.state.model_picker_open);
    assert!(app.state.pending_route_provider_id.get().is_none());
    assert!(!app.state.model_selection_in_flight);
    // The cancel action took the navigation (as the Local provider) before the screen closed.
    assert!(app.state.selection_coordinator.navigation_token() > *read.lock().expect("lock"));
    assert_eq!(app.focus.active_id(), Some("composer"));
}

#[test]
fn a_pending_provider_is_highlighted_when_the_picker_opens() {
    let mut steps = vec![call(|app, _| {
        app.state
            .pending_route_provider_id
            .set(Some(ProviderId::Mistral));
    })];
    steps.extend(settle(2));
    steps.push(open());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    let screen = shown(&ran.pictures[0]);
    assert!(screen.contains("> Mistral Vibe CLI"), "{screen}");
    assert!(!screen.contains("> OpenAI"), "{screen}");
}

#[test]
fn enter_on_a_provider_uses_it_through_the_provider_action() {
    // Anthropic is the second row; its saved model is checked with its runtime.
    let fake = app_models::FakeRuntime::new(
        ProviderId::Anthropic,
        ubume_core::provider_runtime::types::ProviderBackendKind::ClaudeCodeAuth,
        vec![app_models::model("opus"), app_models::model("sonnet")],
        |_| {
            Ok(app_models::ready(
                ProviderId::Anthropic,
                ubume_core::provider_runtime::types::ProviderBackendKind::ClaudeCodeAuth,
            ))
        },
    );
    let installed = Arc::clone(&fake);
    let mut steps = vec![call(move |app, _| {
        installed.install(&app.services.registry);
        app.state.registry_nonce.update(|nonce| nonce + 1);
    })];
    steps.extend(settle(2));
    steps.push(open());
    steps.extend(keys(&[DOWN, ENTER]));
    steps.extend(settle(6));
    let (ran, _held) = run(&Setup::claude(), steps);
    let checked = fake.validations.lock().expect("validations").clone();
    assert_eq!(checked.len(), 1, "{checked:?}");
    assert_eq!(checked[0].provider_id, ProviderId::Anthropic);
    assert_eq!(checked[0].model_id, "opus");
    assert_eq!(ran.screen, Screen::Main);
}

#[test]
fn m_opens_the_model_picker_of_the_highlighted_provider() {
    let mut steps = vec![open()];
    steps.extend(settle(3));
    steps.extend(keys(&[DOWN, "m"]));
    steps.extend(settle(4));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::ModelPicker);
    assert_eq!(
        *ran.app.state.pending_route_provider_id.get(),
        Some(ProviderId::Anthropic)
    );
    assert!(ran.app.state.model_picker_open);
    assert!(shown(&ran.pictures[0]).contains("Select model · Claude"));
}

#[test]
fn the_local_list_shows_the_status_of_each_server_as_it_changes() {
    let mut steps = vec![open()];
    steps.extend(to_local_list());
    steps.push(Step::Snap);
    steps.push(call(|app, _| {
        app.state.local_backend_statuses.set(LocalBackendStatuses {
            lm_studio: Some(LocalBackendStatus {
                state: LocalBackendState::Ready,
                label: "Running · gamma".to_string(),
            }),
            unsloth: Some(LocalBackendStatus {
                state: LocalBackendState::NotRunning,
                label: "Not running".to_string(),
            }),
        });
    }));
    steps.extend(settle(2));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    let first = shown(&ran.pictures[0]);
    assert!(first.contains("LM Studio — Not checked"), "{first}");
    assert!(first.contains("Unsloth — Not checked"), "{first}");
    let second = shown(&ran.pictures[1]);
    assert!(second.contains("LM Studio — Running · gamma"), "{second}");
    assert!(second.contains("Unsloth — Not running"), "{second}");
}

#[test]
fn the_message_of_a_local_selection_shows_in_the_local_list_with_its_spaces_collapsed() {
    let mut steps = vec![open()];
    steps.extend(to_local_list());
    steps.push(call(|app, _| {
        let coordinator = &mut app.state.selection_coordinator;
        let transition = coordinator.begin_local(
            LocalBackendId::LmStudio,
            "connection",
            &ProviderWorkspaceOverride::default(),
        );
        coordinator.update_local(
            &transition,
            LocalSelectionChanges {
                phase: Some(LocalSelectionPhase::Failed),
                message: Some(Some("  The server\n\nsaid   no ".to_string())),
                ..LocalSelectionChanges::default()
            },
        );
    }));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    let screen = shown(&ran.pictures[0]);
    assert!(
        screen.contains("Local Backends   The server said no"),
        "{screen}"
    );
}

#[test]
fn r_in_the_local_list_checks_both_servers() {
    let mut steps = vec![open()];
    steps.extend(to_local_list());
    steps.extend(keys(&["r"]));
    steps.extend(settle(20));
    steps.push(Step::Snap);
    let (ran, held) = run(&Setup::local(&["alpha", "beta"]), steps);
    let screen = shown(&ran.pictures[0]);
    // The server of LM Studio answers; Unsloth has no key.
    assert!(screen.contains("LM Studio — Running · alpha"), "{screen}");
    assert!(!screen.contains("Not checked"), "{screen}");
    let paths: Vec<String> = held
        .server
        .as_ref()
        .expect("a server")
        .requests()
        .iter()
        .map(|request| request.path.clone())
        .collect();
    assert!(paths.iter().any(|path| path == "/v1/models"), "{paths:?}");
}

#[test]
fn leaving_the_local_list_gives_up_the_local_selection() {
    let mut steps = vec![open()];
    steps.extend(to_local_list());
    steps.push(call(|app, _| {
        app.state.selection_coordinator.begin_local(
            LocalBackendId::LmStudio,
            "connection",
            &ProviderWorkspaceOverride::default(),
        );
        app.state
            .pending_route_provider_id
            .set(Some(ProviderId::Local));
        app.state.model_selection_in_flight = true;
    }));
    steps.extend(settle(2));
    steps.push(check(|app| {
        assert!(app.state.selection_coordinator.candidate.is_some());
    }));
    steps.extend(keys(&[ESC]));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    let app = &ran.app;
    assert!(app.state.selection_coordinator.candidate.is_none());
    assert!(app.state.pending_route_provider_id.get().is_none());
    assert!(!app.state.model_selection_in_flight);
    // Back on the list of providers, still open.
    assert_eq!(ran.screen, Screen::ProviderPicker);
    assert!(shown(&ran.pictures[0]).contains("Providers   Enter use"));
}

#[test]
fn the_highlight_stays_on_the_last_row_of_the_local_list() {
    let mut steps = vec![open()];
    steps.extend(to_local_list());
    steps.extend(keys(&[DOWN]));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    let screen = shown(&ran.pictures[0]);
    assert!(screen.contains("> Unsloth"), "{screen}");
    // Down again stays on the last row.
    let mut steps = vec![open()];
    steps.extend(to_local_list());
    steps.extend(keys(&[DOWN, DOWN, DOWN]));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    assert!(shown(&ran.pictures[0]).contains("> Unsloth"));
}

// ─── Provider setup ──────────────────────────────────────────────────────────────────────

fn setup_for(provider: ProviderId) -> Vec<Step> {
    let mut steps = vec![call(move |app, cx| {
        handle_provider_action(app, cx, provider, ProviderPickerAction::Launch, None);
    })];
    steps.extend(settle(6));
    steps
}

#[test]
fn a_provider_that_cannot_be_launched_opens_the_setup_prompt() {
    let mut steps = setup_for(ProviderId::Openai);
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::ProviderSetup);
    assert_eq!(
        *ran.app.state.provider_setup.get(),
        Some(ProviderId::Openai)
    );
    let screen = shown(&ran.pictures[0]);
    assert!(screen.contains("OpenAI is not ready"), "{screen}");
    assert!(screen.contains("Install OpenAI and sign in"), "{screen}");
}

#[test]
fn cancelling_the_setup_goes_back_to_the_picker() {
    let mut steps = setup_for(ProviderId::Openai);
    steps.extend(keys(&[DOWN, ENTER]));
    steps.extend(settle(3));
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::ProviderPicker);
    assert!(ran.app.state.provider_setup.get().is_none());
}

#[test]
fn escape_cancels_the_setup_too() {
    let mut steps = setup_for(ProviderId::Anthropic);
    steps.extend(keys(&[ESC]));
    steps.extend(settle(3));
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::ProviderPicker);
    assert!(ran.app.state.provider_setup.get().is_none());
}

#[test]
fn installing_runs_the_setup_in_the_terminal_and_closes_the_screen() {
    let ran_setup: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&ran_setup);
    let mut steps = vec![call(move |app, _| {
        let log = Arc::clone(&log);
        app.hooks.provider_route.seams = LaunchSeams {
            setup: Some(Arc::new(move |setup, _cwd| {
                log.lock().expect("lock").push(setup.command.clone());
                SetupEnd::Exited(Some(0))
            })),
            ..LaunchSeams::default()
        };
    })];
    steps.extend(setup_for(ProviderId::Openai));
    steps.extend(keys(&[ENTER]));
    steps.extend(settle(6));
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::Main);
    assert!(ran.app.state.provider_setup.get().is_none());
    // One setup ran, through the shell of the platform, in the terminal the screen lent.
    assert_eq!(ran_setup.lock().expect("lock").len(), 1);
    assert_eq!(
        notices(&ran.app),
        [(
            "OpenAI setup".to_string(),
            "Installation and setup finished. Reopen the provider picker to launch it.".to_string()
        )]
    );
}

#[test]
fn a_provider_without_an_install_plan_offers_to_retry_the_launch() {
    let mut steps = vec![call(|app, _| {
        // Nothing may start: the check for the tool says it is missing.
        app.hooks.provider_route.seams = LaunchSeams {
            command_exists: Some(Arc::new(|_| false)),
            ..LaunchSeams::default()
        };
        app.state.provider_setup.set(Some(ProviderId::Local));
        app.state.screen.set(Screen::ProviderSetup);
    })];
    steps.extend(settle(3));
    steps.push(Step::Snap);
    steps.extend(keys(&[ENTER]));
    steps.extend(settle(8));
    let (ran, _held) = run(&Setup::claude(), steps);
    let screen = shown(&ran.pictures[0]);
    assert!(screen.contains("I installed it — retry launch"), "{screen}");
    assert!(
        screen.contains("Install Local manually, then retry the launch?"),
        "{screen}"
    );
    // The reference sets the bypass, closes the prompt, and launches: the launch has no
    // command to run, so it only says that it is starting and then why it could not.
    assert!(ran.app.state.provider_setup.get().is_none());
    assert_eq!(ran.screen, Screen::Main);
    assert!(!ran.app.state.provider_launch_bypass);
    let said = notices(&ran.app);
    assert_eq!(said[0].0, "Provider launch");
    assert_eq!(
        said[0].1,
        "Suspending Ubume and launching Local. Ubume will resume when the external CLI exits."
    );
}

#[test]
fn the_setup_screen_is_empty_when_no_provider_is_being_set_up() {
    let mut steps = vec![call(|app, _| app.state.screen.set(Screen::ProviderSetup))];
    steps.extend(settle(3));
    steps.push(Step::Snap);
    steps.push(call(|app, _| {
        app.state.provider_setup.set(Some(ProviderId::Anthropic));
    }));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    steps.push(call(|app, _| app.state.provider_setup.set(None)));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    assert!(!shown(&ran.pictures[0]).contains("is not ready"));
    assert!(shown(&ran.pictures[1]).contains("Anthropic is not ready"));
    // The component goes when the provider does, and the keys no longer reach it.
    assert!(!shown(&ran.pictures[2]).contains("is not ready"));
    assert!(ran.app.focus.active_id() != Some("provider-setup"));
    let _ = key_step;
}

#[test]
fn a_second_escape_closes_the_provider_picker_after_leaving_the_local_list() {
    let mut steps = vec![open()];
    steps.extend(to_local_list());
    steps.extend(settle(40));
    steps.extend(keys(&[ESC]));
    steps.extend(settle(3));
    steps.push(check(|app| {
        assert_eq!(*app.state.screen.get(), Screen::ProviderPicker)
    }));
    steps.extend(keys(&[ESC]));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::Main);
    let screen = shown(&ran.pictures[0]);
    assert!(!screen.contains("Providers   Enter use"), "{screen}");
}
