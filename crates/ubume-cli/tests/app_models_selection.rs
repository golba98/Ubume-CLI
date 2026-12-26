//! Switching to a model: the order of candidate, validation, connection, save, publish and
//! notice, and every way it can end early. The cases of the reference's `modelRecovery`,
//! `claudeReasoningSelection` and `localBackendSelection` tests that these hooks can answer.

mod app_models;
mod app_support;

use std::sync::Arc;

use app_models::{
    FakeRuntime, Gate, contents, model, notices, open_gate_on_next_commit, ready, refused,
    with_levels,
};
use app_support::{app, prepared, run_app, saved_config};
use ubume_cli::app::App;
use ubume_cli::app::models::selection_logic::{
    CONNECTION_CHANGED_MESSAGE, SELECTION_SAVE_FAILED_MESSAGE,
};
use ubume_cli::app::models::use_model_selection::{
    cycle_mode_with_notice, set_mode_with_notice, set_model_and_reasoning_with_notice,
    set_model_with_notice, set_plan_mode_with_notice, set_reasoning_with_notice,
    toggle_plan_mode_with_notice,
};
use ubume_cli::runtime::event_loop::{Application, Exit};
use ubume_core::Host;
use ubume_core::config::settings::Mode;
use ubume_core::models::model_catalog::provider_connection_key;
use ubume_core::models::selection_coordinator::SelectedModelStatus;
use ubume_core::provider_launcher::types::{
    ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_launcher::workspace_config::saved_model_reasoning;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderModel, ReasoningControl};
use ubume_core::session::types::Screen;
use ubume_testkit::IsolatedEnv;

const GOOGLE: ProviderBackendKind = ProviderBackendKind::AntigravityCliAuth;
const CLAUDE: ProviderBackendKind = ProviderBackendKind::ClaudeCodeAuth;

struct Setup {
    _sandbox: IsolatedEnv,
    host: Host,
    app: App,
    google: Arc<FakeRuntime>,
    anthropic: Arc<FakeRuntime>,
}

/// A home whose saved route is Claude's `opus`, with fake Google and Claude providers. Google
/// lists `working` and `withdrawn`; its check says ready for `working` only.
fn setup() -> Setup {
    let (sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let google = FakeRuntime::new(
        ProviderId::Google,
        GOOGLE,
        vec![model("working"), model("other")],
        |request| {
            Ok(if request.route.model_id == "working" {
                ready(ProviderId::Google, GOOGLE)
            } else {
                refused(
                    ProviderId::Google,
                    GOOGLE,
                    &format!("Please log in to use {}.", request.route.model_id),
                )
            })
        },
    );
    let anthropic = FakeRuntime::new(
        ProviderId::Anthropic,
        CLAUDE,
        vec![model("opus"), model("sonnet")],
        |_| Ok(ready(ProviderId::Anthropic, CLAUDE)),
    );
    google.install(&app.services.registry);
    anthropic.install(&app.services.registry);
    // The reference's fixture starts with an empty model list on the screen.
    app.commit();
    Setup {
        _sandbox: sandbox,
        host,
        app,
        google,
        anthropic,
    }
}

fn connection(app: &App, host: &Host, provider: ProviderId) -> String {
    provider_connection_key(
        host,
        provider,
        &app.services.workspace_root,
        app.state.provider_workspace_config.get(),
        None,
    )
}

fn select(
    setup: &mut Setup,
    model: &'static str,
    reasoning: &'static str,
    provider: ProviderId,
) -> Exit {
    run_app(&mut setup.app, move |app, cx| {
        set_model_and_reasoning_with_notice(app, cx, model, reasoning, Some(provider), None);
    })
}

fn saved_model(host: &Host) -> Option<(ProviderId, String)> {
    saved_config(host)
        .active_route
        .map(|route| (route.provider_id, route.model_id))
}

#[test]
fn a_validated_model_is_saved_then_published_then_the_picker_closes() {
    let mut setup = setup();
    assert_eq!(
        select(&mut setup, "working", "", ProviderId::Google),
        Exit::Idle
    );
    let app = &setup.app;
    assert_eq!(
        saved_model(&setup.host),
        Some((ProviderId::Google, "working".to_string()))
    );
    assert_eq!(app.derived.active_route.provider_id, ProviderId::Google);
    assert_eq!(app.derived.runtime().model, "working");
    // No level was picked, so the provider's own default applies.
    assert_eq!(app.derived.runtime().reasoning_level, "");
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert_eq!(*app.state.pending_route_provider_id.get(), None);
    assert!(!app.state.model_selection_in_flight);
    assert!(!app.state.model_picker_open);
    assert!(contents(app, "error").is_empty());
    let evidence = app
        .state
        .selection_coordinator
        .state(&connection(app, &setup.host, ProviderId::Google), "working");
    assert_eq!(
        evidence.map(|state| state.status),
        Some(SelectedModelStatus::Provisional)
    );
    assert!(app.state.selection_coordinator.interactive_selection);
    assert_eq!(setup.google.validations.lock().expect("seen").len(), 1);
    assert!(app.state.selection_coordinator.candidate.is_none());
}

#[test]
fn a_model_the_provider_refuses_opens_its_picker_and_changes_nothing() {
    for _ in 0..3 {
        let mut setup = setup();
        let name: &'static str = "other";
        select(&mut setup, name, "", ProviderId::Google);
        let app = &setup.app;
        assert_eq!(app.derived.active_route.model_id, "opus");
        assert_eq!(
            saved_model(&setup.host),
            Some((ProviderId::Anthropic, "opus".to_string()))
        );
        assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
        assert_eq!(
            *app.state.pending_route_provider_id.get(),
            Some(ProviderId::Google)
        );
        assert!(app.state.model_picker_open);
        assert!(!app.state.model_selection_in_flight);
        assert_eq!(
            notices(app).last().cloned(),
            Some((
                "error",
                "Selection unavailable".to_string(),
                format!("Please log in to use {name}.")
            ))
        );
        assert_eq!(app.derived.runtime().model, "opus");
        // A refusal about signing in is not proof the model is gone.
        let evidence = app
            .state
            .selection_coordinator
            .state(&connection(app, &setup.host, ProviderId::Google), name);
        assert_eq!(evidence.map(|state| state.status), None);
        assert_eq!(
            app.state.provider_route_errors.get("google").cloned(),
            Some(format!("Please log in to use {name}."))
        );
    }
}

#[test]
fn a_model_missing_from_a_complete_catalog_is_unavailable_without_asking_the_provider() {
    let mut setup = setup();
    select(&mut setup, "nonexistent", "", ProviderId::Google);
    let app = &setup.app;
    assert!(setup.google.validations.lock().expect("seen").is_empty());
    let last = notices(app).pop().expect("a notice");
    assert_eq!(last.1, "Selection unavailable");
    assert!(last.2.contains("unavailable or unsupported"));
    assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
}

#[test]
fn a_rejected_model_is_remembered_against_the_connection_not_the_provider() {
    let mut setup = setup();
    setup.google = FakeRuntime::new(
        ProviderId::Google,
        GOOGLE,
        vec![model("working")],
        |request| {
            let mut result = refused(ProviderId::Google, GOOGLE, "model not found");
            result.failure = Some(
                ubume_core::provider_runtime::failures::classify_provider_failure(
                    &format!(
                        "model {} not found: 404 model unavailable",
                        request.route.model_id
                    ),
                    None,
                ),
            );
            Ok(result)
        },
    );
    setup.google.install(&setup.app.services.registry);
    select(&mut setup, "gemini-old", "", ProviderId::Google);
    let app = &setup.app;
    let evidence = app.state.selection_coordinator.state(
        &connection(app, &setup.host, ProviderId::Google),
        "gemini-old",
    );
    assert_eq!(
        evidence.map(|state| state.status),
        Some(SelectedModelStatus::Unavailable)
    );
    assert!(!app.state.provider_route_errors.contains_key("google"));
    let last = notices(app).pop().expect("a notice");
    assert_eq!(last.1, "Selection unavailable");
    assert!(last.2.contains("gemini-old"));
    assert!(last.2.contains("unavailable or unsupported"));
}

#[test]
fn a_failed_save_cannot_partly_commit_the_model() {
    let mut setup = setup();
    let data = setup._sandbox.root().join("data");
    std::fs::remove_dir_all(&data).expect("removed");
    std::fs::write(&data, "a file where the folder should be").expect("written");
    select(&mut setup, "working", "", ProviderId::Google);
    let app = &setup.app;
    assert_eq!(app.derived.runtime().model, "opus");
    assert_eq!(app.derived.active_route.model_id, "opus");
    assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
    assert_eq!(
        contents(app, "error").last().map(String::as_str),
        Some(SELECTION_SAVE_FAILED_MESSAGE)
    );
    let titles: Vec<String> = notices(app).into_iter().map(|n| n.1).collect();
    assert_eq!(titles, ["Route save failed", "Selection unavailable"]);
    assert_eq!(
        app.state
            .selection_coordinator
            .state(&connection(app, &setup.host, ProviderId::Google), "working"),
        None
    );
}

#[test]
fn a_connection_that_changes_while_it_is_checked_cannot_activate_the_model() {
    let mut setup = setup();
    let gate = Gate::new();
    let slow = Arc::clone(&gate);
    setup.google = FakeRuntime::new(
        ProviderId::Google,
        GOOGLE,
        vec![model("working")],
        move |_| {
            slow.pass();
            Ok(ready(ProviderId::Google, GOOGLE))
        },
    );
    setup.google.install(&setup.app.services.registry);
    run_app(&mut setup.app, move |app, cx| {
        set_model_and_reasoning_with_notice(app, cx, "working", "", Some(ProviderId::Google), None);
        // The command that reaches Google changes before the check ends.
        let mut config = app.state.provider_workspace_config.latest().clone();
        let mut providers = config.providers.clone().unwrap_or_default();
        providers.insert(
            ProviderId::Google,
            ProviderWorkspaceOverride {
                antigravity_command_path: Some("changed-fixture-command".to_string()),
                ..ProviderWorkspaceOverride::default()
            },
        );
        config.providers = Some(providers);
        app.state.provider_workspace_config.set(config);
        // The check answers once the change is drawn.
        let _ = cx;
        gate.open();
    });
    let app = &setup.app;
    assert_eq!(app.derived.active_route.provider_id, ProviderId::Anthropic);
    assert_eq!(
        saved_model(&setup.host),
        Some((ProviderId::Anthropic, "opus".to_string()))
    );
    assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
    assert_eq!(
        *app.state.pending_route_provider_id.get(),
        Some(ProviderId::Google)
    );
    assert_eq!(
        contents(app, "error").last().map(String::as_str),
        Some(CONNECTION_CHANGED_MESSAGE)
    );
}

#[test]
fn a_user_who_cancels_leaves_the_route_and_the_screen_alone() {
    let mut setup = setup();
    run_app(&mut setup.app, |app, cx| {
        set_model_and_reasoning_with_notice(app, cx, "working", "", Some(ProviderId::Google), None);
        app.state.selection_coordinator.cancel();
    });
    let app = &setup.app;
    assert_eq!(app.derived.active_route.provider_id, ProviderId::Anthropic);
    assert_eq!(
        saved_model(&setup.host),
        Some((ProviderId::Anthropic, "opus".to_string()))
    );
    assert!(notices(app).is_empty());
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert_eq!(
        *app.state.pending_route_provider_id.get(),
        Some(ProviderId::Google)
    );
}

#[test]
fn an_older_activation_cannot_overwrite_a_newer_provider_selection() {
    let mut setup = setup();
    let gate = Gate::new();
    let slow = Arc::clone(&gate);
    setup.google = FakeRuntime::new(
        ProviderId::Google,
        GOOGLE,
        vec![model("working")],
        move |_| {
            slow.pass();
            Ok(ready(ProviderId::Google, GOOGLE))
        },
    );
    setup.google.install(&setup.app.services.registry);
    open_gate_on_next_commit(&mut setup.app, &gate);
    run_app(&mut setup.app, |app, cx| {
        set_model_and_reasoning_with_notice(app, cx, "working", "", Some(ProviderId::Google), None);
        set_model_and_reasoning_with_notice(
            app,
            cx,
            "sonnet",
            "",
            Some(ProviderId::Anthropic),
            None,
        );
    });
    let app = &setup.app;
    assert_eq!(app.derived.active_route.provider_id, ProviderId::Anthropic);
    assert_eq!(app.derived.active_route.model_id, "sonnet");
    assert_eq!(
        saved_model(&setup.host),
        Some((ProviderId::Anthropic, "sonnet".to_string()))
    );
    assert_eq!(setup.google.validations.lock().expect("seen").len(), 1);
    assert!(notices(app).is_empty());
    assert!(!app.state.model_selection_in_flight);
}

#[test]
fn a_late_failed_selection_cannot_attach_an_error_to_a_newer_successful_route() {
    let mut setup = setup();
    let gate = Gate::new();
    let slow = Arc::clone(&gate);
    setup.google = FakeRuntime::new(
        ProviderId::Google,
        GOOGLE,
        vec![model("working")],
        move |_| {
            slow.pass();
            Ok(refused(
                ProviderId::Google,
                GOOGLE,
                "Model working is unavailable",
            ))
        },
    );
    setup.google.install(&setup.app.services.registry);
    open_gate_on_next_commit(&mut setup.app, &gate);
    run_app(&mut setup.app, |app, cx| {
        set_model_and_reasoning_with_notice(app, cx, "working", "", Some(ProviderId::Google), None);
        set_model_and_reasoning_with_notice(
            app,
            cx,
            "sonnet",
            "",
            Some(ProviderId::Anthropic),
            None,
        );
    });
    let app = &setup.app;
    assert!(notices(app).is_empty());
    assert_eq!(app.derived.active_route.provider_id, ProviderId::Anthropic);
    assert_eq!(*app.state.screen.get(), Screen::Main);
}

/// What a provider picker opened during the check looks like to the selection.
fn open_provider_picker_during(app: &mut App) {
    app.state.selection_coordinator.navigate(None);
    app.state.screen.set(Screen::ProviderPicker);
}

#[test]
fn a_late_failure_cannot_close_a_provider_picker_opened_during_validation() {
    let mut setup = setup();
    let gate = Gate::new();
    let slow = Arc::clone(&gate);
    setup.google = FakeRuntime::new(
        ProviderId::Google,
        GOOGLE,
        vec![model("working")],
        move |_| {
            slow.pass();
            Ok(refused(
                ProviderId::Google,
                GOOGLE,
                "Model working is unavailable",
            ))
        },
    );
    setup.google.install(&setup.app.services.registry);
    run_app(&mut setup.app, move |app, cx| {
        set_model_and_reasoning_with_notice(app, cx, "working", "", Some(ProviderId::Google), None);
        open_provider_picker_during(app);
        gate.open();
        let _ = cx;
    });
    let app = &setup.app;
    assert_eq!(*app.state.screen.get(), Screen::ProviderPicker);
    assert!(!app.state.model_selection_in_flight);
    assert_eq!(
        saved_model(&setup.host),
        Some((ProviderId::Anthropic, "opus".to_string()))
    );
}

#[test]
fn a_late_success_cannot_close_a_provider_picker_opened_during_validation() {
    let mut setup = setup();
    let gate = Gate::new();
    let slow = Arc::clone(&gate);
    setup.google = FakeRuntime::new(
        ProviderId::Google,
        GOOGLE,
        vec![model("working")],
        move |_| {
            slow.pass();
            Ok(ready(ProviderId::Google, GOOGLE))
        },
    );
    setup.google.install(&setup.app.services.registry);
    run_app(&mut setup.app, move |app, cx| {
        set_model_and_reasoning_with_notice(app, cx, "working", "", Some(ProviderId::Google), None);
        open_provider_picker_during(app);
        gate.open();
        let _ = cx;
    });
    let app = &setup.app;
    assert_eq!(*app.state.screen.get(), Screen::ProviderPicker);
    assert!(!app.state.model_selection_in_flight);
    // The route was valid, so it is saved; only the screen is left alone.
    assert_eq!(
        saved_model(&setup.host),
        Some((ProviderId::Google, "working".to_string()))
    );
}

#[test]
fn a_check_that_fails_to_run_is_classified_and_recovered() {
    let mut setup = setup();
    setup.google = FakeRuntime::new(ProviderId::Google, GOOGLE, vec![model("working")], |_| {
        Err("The check crashed: 401 Unauthorized".to_string())
    });
    setup.google.install(&setup.app.services.registry);
    select(&mut setup, "working", "", ProviderId::Google);
    let app = &setup.app;
    assert_eq!(
        notices(app).last().cloned(),
        Some((
            "error",
            "Selection unavailable".to_string(),
            "The check crashed: 401 Unauthorized".to_string()
        ))
    );
    assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
    assert_eq!(app.derived.active_route.model_id, "opus");
}

#[test]
fn a_selection_without_a_provider_goes_to_the_one_the_picker_shows() {
    let mut setup = setup();
    run_app(&mut setup.app, |app, cx| {
        app.state
            .pending_route_provider_id
            .set(Some(ProviderId::Google));
        app.commit();
        set_model_with_notice(app, cx, "working");
    });
    assert_eq!(
        setup.app.derived.active_route.provider_id,
        ProviderId::Google
    );
    assert_eq!(setup.app.derived.runtime().model, "working");
    // Without a pending provider it is the active one.
    let mut setup = self::setup();
    run_app(&mut setup.app, |app, cx| {
        set_model_with_notice(app, cx, "sonnet")
    });
    assert_eq!(
        setup.app.derived.active_route.provider_id,
        ProviderId::Anthropic
    );
    assert_eq!(setup.app.derived.runtime().model, "sonnet");
    assert_eq!(setup.anthropic.validations.lock().expect("seen").len(), 1);
}

#[test]
fn a_model_that_lacks_the_picked_level_is_selected_with_the_next_lower_one() {
    let mut setup = setup();
    let efforts = ["low", "medium", "high", "xhigh", "max"];
    setup.anthropic = FakeRuntime::new(
        ProviderId::Anthropic,
        CLAUDE,
        vec![
            // The one that is in use.
            model("opus"),
            with_levels("claude-opus-5-5", &efforts, Some("medium")),
            with_levels("claude-sonnet-5-5", &efforts, Some("medium")),
            with_levels(
                "claude-opus-4-6",
                &["low", "medium", "high", "max"],
                Some("high"),
            ),
        ],
        |_| Ok(ready(ProviderId::Anthropic, CLAUDE)),
    );
    setup.anthropic.install(&setup.app.services.registry);
    for effort in ["xhigh", "max"] {
        select(
            &mut setup,
            "claude-sonnet-5-5",
            effort,
            ProviderId::Anthropic,
        );
        assert_eq!(setup.app.derived.runtime().reasoning_level, effort);
        let config: ProviderWorkspaceConfig = saved_config(&setup.host);
        let route = config.active_route.as_ref().expect("a route");
        assert_eq!(route.reasoning.as_deref(), Some(effort));
        assert_eq!(
            saved_model_reasoning(&config, ProviderId::Anthropic, "claude-sonnet-5-5", None)
                .as_deref(),
            Some(effort)
        );
    }
    select(
        &mut setup,
        "claude-opus-4-6",
        "xhigh",
        ProviderId::Anthropic,
    );
    let app = &setup.app;
    assert_eq!(app.derived.active_route.model_id, "claude-opus-4-6");
    assert_eq!(app.derived.runtime().reasoning_level, "high");
    let checked = setup.anthropic.validations.lock().expect("seen");
    assert_eq!(checked.len(), 3);
    assert_eq!(checked[2].reasoning.as_deref(), Some("high"));
    // What was picked stays saved, for when the model offers it.
    let route = saved_config(&setup.host).active_route.expect("a route");
    assert_eq!(route.reasoning.as_deref(), Some("xhigh"));
    assert_eq!(contents(app, "error"), [""; 0]);
    assert_eq!(
        notices(app).last().cloned(),
        Some((
            "system",
            "Reasoning adjusted".to_string(),
            "claude-opus-4-6 does not offer XHigh reasoning, so High is used.".to_string()
        ))
    );
}

#[test]
fn a_claude_model_that_takes_no_level_is_selected_without_one() {
    let mut setup = setup();
    let without = ProviderModel {
        reasoning_control: Some(ReasoningControl::Unsupported),
        ..model("haiku")
    };
    setup.anthropic = FakeRuntime::new(
        ProviderId::Anthropic,
        CLAUDE,
        vec![without, model("sonnet")],
        |_| Ok(ready(ProviderId::Anthropic, CLAUDE)),
    );
    setup.anthropic.install(&setup.app.services.registry);
    select(&mut setup, "haiku", "high", ProviderId::Anthropic);
    assert_eq!(setup.app.derived.active_route.model_id, "haiku");
    assert_eq!(setup.app.derived.active_route.reasoning, None);
    assert_eq!(setup.app.derived.runtime().reasoning_level, "");
    // Nothing is known about this one, and Claude Code judges a level itself.
    select(&mut setup, "sonnet", "high", ProviderId::Anthropic);
    assert_eq!(setup.app.derived.runtime().reasoning_level, "high");
    let checked = setup.anthropic.validations.lock().expect("seen");
    let sent: Vec<_> = checked
        .iter()
        .map(|route| route.reasoning.as_deref())
        .collect();
    assert_eq!(sent, [Some(""), Some("high")]);
}

#[test]
fn modes_plan_mode_and_reasoning_say_what_changed() {
    let mut setup = setup();
    run_app(&mut setup.app, |app, cx| {
        set_mode_with_notice(app, cx, Mode::AutoEdit);
        set_plan_mode_with_notice(app, cx, true);
    });
    assert_eq!(setup.app.derived.runtime().mode, Mode::AutoEdit);
    assert!(setup.app.derived.runtime().plan_mode);
    assert_eq!(
        contents(&setup.app, "system"),
        ["Execution mode switched to Auto.", "Plan mode enabled."]
    );
    run_app(&mut setup.app, |app, cx| {
        toggle_plan_mode_with_notice(app, cx)
    });
    assert!(!setup.app.derived.runtime().plan_mode);
    assert_eq!(
        contents(&setup.app, "system").last().map(String::as_str),
        Some("Plan mode disabled.")
    );
    run_app(&mut setup.app, cycle_mode_with_notice);
    // Auto goes to Full Access, which has no notice of its own.
    assert_eq!(setup.app.derived.runtime().mode, Mode::FullAuto);
    run_app(&mut setup.app, cycle_mode_with_notice);
    assert!(setup.app.derived.runtime().plan_mode);
    run_app(&mut setup.app, cycle_mode_with_notice);
    assert_eq!(setup.app.derived.runtime().mode, Mode::Suggest);
    assert!(!setup.app.derived.runtime().plan_mode);
}

#[test]
fn reasoning_the_model_does_not_offer_is_refused_and_a_block_comes_first() {
    let mut setup = setup();
    FakeRuntime::new(
        ProviderId::Anthropic,
        CLAUDE,
        vec![
            with_levels("opus", &["low", "medium"], Some("medium")),
            model("sonnet"),
        ],
        |_| Ok(ready(ProviderId::Anthropic, CLAUDE)),
    )
    .install(&setup.app.services.registry);
    run_app(&mut setup.app, |app, cx| {
        app.state.route_choice_required = Some("Pick a model first.".to_string());
        set_reasoning_with_notice(app, cx, "high");
    });
    assert_eq!(
        notices(&setup.app),
        [
            (
                "error",
                "Select a route first".to_string(),
                "Pick a model first.".to_string()
            ),
            // The saved level, which this list of models does not have.
            (
                "system",
                "Reasoning adjusted".to_string(),
                "opus does not offer High reasoning, so Medium is used.".to_string()
            ),
        ]
    );
    setup.app.state.route_choice_required = None;
    run_app(&mut setup.app, |app, cx| {
        set_reasoning_with_notice(app, cx, "max");
    });
    assert_eq!(
        notices(&setup.app).last().cloned(),
        Some((
            "error",
            "Reasoning unavailable".to_string(),
            "opus does not offer Max reasoning. It offers Low, Medium.".to_string()
        ))
    );
    assert_eq!(setup.app.derived.runtime().reasoning_level, "medium");
    run_app(&mut setup.app, |app, cx| {
        set_reasoning_with_notice(app, cx, "low");
    });
    assert_eq!(setup.app.derived.runtime().reasoning_level, "low");
    assert_eq!(
        notices(&setup.app).pop().expect("a notice").2,
        "Reasoning level is now Low."
    );
    // Nothing is known about this one: only a name that no model uses is refused.
    select(&mut setup, "sonnet", "", ProviderId::Anthropic);
    for (level, title) in [
        ("hihg", "Reasoning unavailable"),
        ("high", "Reasoning updated"),
    ] {
        run_app(&mut setup.app, move |app, cx| {
            set_reasoning_with_notice(app, cx, level);
        });
        assert_eq!(notices(&setup.app).pop().expect("a notice").1, title);
    }
}
