//! Picking a reasoning level in the running application: the model picker, `/reasoning`, and
//! what is said about a model that has no choice.

mod app_conversation;
mod app_models;
mod app_overlays;
mod app_support;
mod overlays_routing;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use app_models::{FakeRuntime, ready, with_levels};
use app_overlays::{Step, call, notices, run_script};
use overlays_routing::{DOWN, ENTER, Held, LEFT, Setup, keys, machine, run, saved, settle, shown};
use ubume_cli::app::conversation::use_resume_flows::resume_conversation;
use ubume_cli::app::models::use_model_catalog::ensure_provider_models;
use ubume_cli::app::overlays::use_overlay_routing::open_reasoning_picker;
use ubume_cli::runtime::event_loop::Application;
use ubume_cli::runtime::input::Delivery;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderModel, ReasoningControl, ReasoningTransport,
};
use ubume_core::session::types::Screen;
use ubume_term::input::parse_input;

/// What the terminal sends for a key or for text, as one read of it.
fn from_the_terminal(text: &str) -> Step {
    let text = text.to_string();
    call(move |app, cx| {
        let key = Delivery::Input {
            text: text.clone(),
            key: parse_input(&text),
        };
        app.input(cx, vec![Delivery::Chunk(text), key]);
    })
}

fn ctrl_o() -> Step {
    from_the_terminal("\x0f")
}

/// Types a command into the composer and presses Enter.
fn typed(command: &str) -> Vec<Step> {
    let mut steps = vec![from_the_terminal(command)];
    steps.extend(settle(3));
    steps.push(from_the_terminal(ENTER));
    steps.extend(settle(3));
    steps
}

/// The Codex route on its second model, for which High was picked.
fn on_the_second_model() -> Setup {
    let mut setup = Setup::codex();
    setup.providers["activeRoute"]["modelId"] = "gpt-5.1".into();
    setup.providers["activeRoute"]["reasoning"] = "high".into();
    setup.providers["providers"]["openai"] = ubume_json::json!({
        "currentModel": "gpt-5.1", "currentReasoning": "high",
        "models": {"gpt-5.1": {"reasoningPreference": "high"}}
    });
    setup
}

/// What was saved as picked for a Codex model.
fn picked(held: &Held, model: &str) -> Option<String> {
    let config = saved(&held.host);
    let openai = config.providers?.get(&ProviderId::Openai)?.clone();
    openai.models?.get(model)?.reasoning_preference.clone()
}

/// The row of a picture that holds `text`.
fn row<'a>(screen: &'a str, text: &str) -> &'a str {
    screen
        .lines()
        .find(|line| line.contains(text))
        .unwrap_or_else(|| panic!("no {text:?} in\n{screen}"))
}

#[test]
fn the_model_picker_opens_on_the_model_in_use_with_its_own_level() {
    let mut steps = settle(2);
    steps.push(ctrl_o());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    // High to Medium, then choose it.
    steps.extend(keys(&[LEFT, ENTER]));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, held) = run(&on_the_second_model(), steps);
    let picker = shown(&ran.pictures[0]);
    let highlighted = row(&picker, "> ");
    assert!(highlighted.contains("GPT-5.1 "), "{picker}");
    assert!(!highlighted.contains("Codex"), "{picker}");
    assert!(picker.contains("Reasoning: High"), "{picker}");

    assert_eq!(ran.app.derived.active_route.model_id, "gpt-5.1");
    // The model does not list Medium: the arrow went from High to Low.
    assert_eq!(ran.app.derived.runtime().reasoning_level, "low");
    assert_eq!(picked(&held, "gpt-5.1").as_deref(), Some("low"));
    let header = shown(&ran.pictures[1]);
    assert!(header.contains("Low"), "{header}");
}

#[test]
fn default_picked_in_the_model_picker_is_saved_shown_and_sent_as_nothing() {
    let (_sandbox, host, _server) = machine(&on_the_second_model());
    // Without a level in Codex's own configuration, nothing picked means none at all.
    let codex = host.env.get("CODEX_HOME").expect("a folder");
    std::fs::remove_file(format!("{codex}/config.toml")).expect("removed");
    let mut steps = settle(12);
    steps.push(ctrl_o());
    steps.extend(settle(3));
    // High, Low, Minimal, Default.
    steps.extend(keys(&[LEFT, LEFT, LEFT]));
    steps.push(Step::Snap);
    steps.extend(keys(&[ENTER]));
    steps.extend(settle(3));
    steps.extend(typed("/status"));
    let ran = run_script(&host, 100, 30, steps);
    let picker = shown(&ran.pictures[0]);
    assert!(picker.contains("Reasoning: Default (Low)"), "{picker}");
    assert_eq!(ran.app.derived.runtime().reasoning_level, "");
    let config = saved(&host);
    let openai = config.providers.expect("providers")[&ProviderId::Openai].clone();
    let model = &openai.models.expect("models")["gpt-5.1"];
    assert_eq!(model.reasoning_preference.as_deref(), Some(""));
    let said = notices(&ran.app);
    assert!(
        said.iter()
            .any(|(_, text)| text.contains("Reasoning: Default (Low)")),
        "{said:?}"
    );
}

#[test]
fn looking_at_another_model_and_back_keeps_the_pick() {
    let mut steps = settle(2);
    steps.push(ctrl_o());
    steps.extend(settle(3));
    steps.extend(keys(&["\x1b[A", LEFT, DOWN, ENTER]));
    steps.extend(settle(3));
    let (ran, held) = run(&on_the_second_model(), steps);
    assert_eq!(ran.app.derived.active_route.model_id, "gpt-5.1");
    assert_eq!(ran.app.derived.runtime().reasoning_level, "high");
    assert_eq!(picked(&held, "gpt-5.1").as_deref(), Some("high"));
}

#[test]
fn reasoning_takes_a_value_and_says_what_is_refused() {
    let mut steps = settle(2);
    steps.extend(typed("/reasoning HIGH"));
    steps.extend(typed("/reasoning default"));
    steps.extend(typed("/reasoning off"));
    let (ran, held) = run(&Setup::codex(), steps);
    let said: Vec<String> = notices(&ran.app)
        .into_iter()
        .map(|(_, text)| text)
        .collect();
    assert_eq!(
        said,
        [
            "Reasoning level is now High.",
            // The level in Codex's own configuration, not the model's.
            "Reasoning level is now Default (High).",
            "gpt-5.1-codex does not offer Off reasoning. It offers Low, Medium, High.",
        ]
    );
    assert_eq!(picked(&held, "gpt-5.1-codex").as_deref(), Some(""));
}

// ─── Providers other than Codex ──────────────────────────────────────────────────────────

/// A provider whose model list is `models`, put in place of the real one.
fn listing(
    provider: ProviderId,
    kind: ProviderBackendKind,
    models: Vec<ProviderModel>,
) -> (Arc<FakeRuntime>, Vec<Step>) {
    let fake = FakeRuntime::new(provider, kind, models, move |_| Ok(ready(provider, kind)));
    let installed = Arc::clone(&fake);
    let mut steps = vec![call(move |app, _| {
        installed.install(&app.services.registry);
        app.state.registry_nonce.update(|nonce| nonce + 1);
    })];
    steps.extend(settle(2));
    steps.push(call(move |app, cx| {
        let _ = ensure_provider_models(app, cx, provider, true);
    }));
    steps.extend(settle(4));
    (fake, steps)
}

fn claude(model: ProviderModel) -> (Arc<FakeRuntime>, Vec<Step>) {
    listing(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        vec![model],
    )
}

fn opus_with(control: ReasoningControl) -> ProviderModel {
    let mut opus = app_models::model("opus");
    opus.reasoning_control = Some(control);
    opus
}

#[test]
fn a_model_without_a_choice_opens_no_panel_and_says_why() {
    for (control, why) in [
        (
            ReasoningControl::Fixed {
                label: "Always thinks".to_string(),
            },
            "The reasoning of opus is fixed: Always thinks.",
        ),
        (
            ReasoningControl::Unsupported,
            "opus takes no reasoning level.",
        ),
        (
            ReasoningControl::Unknown,
            // The saved route has High picked, and Claude Code judges levels itself.
            "Claude Code has not said which reasoning levels opus offers, so High is sent as it \
             is. /reasoning default takes it back.",
        ),
    ] {
        let (_, mut steps) = claude(opus_with(control));
        steps.push(call(open_reasoning_picker));
        steps.extend(settle(3));
        let (ran, _held) = run(&Setup::claude(), steps);
        assert_eq!(ran.screen, Screen::Main, "{why}");
        let said = notices(&ran.app);
        assert!(said.iter().any(|(_, text)| text == why), "{why}: {said:?}");
    }
}

#[test]
fn a_model_nothing_is_known_about_is_looked_up_again_at_its_own_provider() {
    let mut setup = Setup::claude();
    setup.providers["activeRoute"] = ubume_json::json!({
        "providerId": "mistral", "modelId": "devstral", "backendKind": "mistral-vibe-cli-auth"
    });
    let (fake, mut steps) = listing(
        ProviderId::Mistral,
        ProviderBackendKind::MistralVibeCliAuth,
        vec![app_models::model("devstral")],
    );
    let before = Arc::clone(&fake);
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    steps.push(call(move |_, _| {
        seen.store(before.refreshes.load(Ordering::SeqCst), Ordering::SeqCst);
    }));
    steps.push(call(open_reasoning_picker));
    steps.extend(settle(4));
    let (ran, _held) = run(&setup, steps);
    let said = notices(&ran.app);
    let why =
        "Mistral Vibe has not said which reasoning levels devstral offers, so its default is used.";
    assert!(said.iter().any(|(_, text)| text == why), "{said:?}");
    assert!(fake.refreshes.load(Ordering::SeqCst) > count.load(Ordering::SeqCst));
}

#[test]
fn a_budget_is_typed_as_a_number_of_tokens() {
    let (_, mut steps) = claude(opus_with(ReasoningControl::Budget {
        min: 1024,
        max: 32000,
        r#default: 8192,
        auto: true,
        can_disable: true,
    }));
    steps.extend(typed("/reasoning 8k"));
    steps.extend(typed("/reasoning default"));
    let (ran, held) = run(&Setup::claude(), steps);
    let said: Vec<String> = notices(&ran.app)
        .into_iter()
        .map(|(_, text)| text)
        .collect();
    assert!(
        said.iter()
            .any(|text| text == "Reasoning level is now 8,000 tokens."),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|text| text == "Reasoning level is now Default (8,192 tokens)."),
        "{said:?}"
    );
    let route = saved(&held.host).active_route.expect("a route");
    assert_eq!(route.reasoning.as_deref().unwrap_or_default(), "");
}

#[test]
fn a_claude_alias_that_is_not_listed_highlights_the_model_it_stands_for() {
    let named = |id: &str, family: &str| {
        let mut model = with_levels(id, &["low", "high"], Some("high"));
        model.family = Some(family.to_string());
        model
    };
    let (_, mut steps) = listing(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        vec![
            named("claude-sonnet-9", "sonnet"),
            named("claude-opus-9", "opus"),
        ],
    );
    steps.push(ctrl_o());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    let picker = shown(&ran.pictures[0]);
    assert!(row(&picker, "> ").contains("claude-opus-9"), "{picker}");
}

// ─── A Claude model that no list names ───────────────────────────────────────────────────

/// The route names a model of the user's own; another one is saved for the provider.
fn on_a_model_of_ones_own() -> (Setup, Vec<Step>) {
    let mut setup = Setup::claude();
    setup.providers["activeRoute"] = ubume_json::json!({
        "providerId": "anthropic", "modelId": "my-own-model", "backendKind": "claude-code-auth"
    });
    setup.providers["providers"]["anthropic"] =
        ubume_json::json!({"currentModel": "claude-sonnet-9"});
    let (_, steps) = listing(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        vec![
            with_levels("claude-opus-9", &["low", "high"], Some("high")),
            with_levels("claude-sonnet-9", &["low", "high"], Some("high")),
        ],
    );
    (setup, steps)
}

#[test]
fn a_model_no_list_names_is_the_one_highlighted_in_the_picker() {
    let (setup, mut steps) = on_a_model_of_ones_own();
    steps.push(ctrl_o());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&setup, steps);
    let picker = shown(&ran.pictures[0]);
    let highlighted = row(&picker, "> ");
    assert!(highlighted.contains("my-own-model"), "{picker}");
    assert!(highlighted.contains('✓'), "{picker}");
}

#[test]
fn reasoning_on_a_model_no_list_names_speaks_about_that_model() {
    let (setup, mut steps) = on_a_model_of_ones_own();
    steps.extend(typed("/reasoning"));
    let (ran, _held) = run(&setup, steps);
    assert_eq!(ran.screen, Screen::Main);
    let why = "Claude Code has not said which reasoning levels my-own-model offers, so its default is \
         used.";
    let said = notices(&ran.app);
    assert!(said.iter().any(|(_, text)| text == why), "{said:?}");
}

// ─── Picks that must stay where they were made ───────────────────────────────────────────

/// The Mistral route names a model that is not listed; `a`, which is, has its own pick.
#[test]
fn the_pick_of_an_unlisted_model_does_not_move_to_the_row_highlighted_instead() {
    let mut setup = Setup::claude();
    setup.providers["activeRoute"] = ubume_json::json!({
        "providerId": "mistral", "modelId": "gone", "backendKind": "mistral-vibe-cli-auth",
        "reasoning": "high"
    });
    setup.providers["providers"]["mistral"] = ubume_json::json!({
        "models": {"a": {"reasoningPreference": "low"}}
    });
    let (_, mut steps) = listing(
        ProviderId::Mistral,
        ProviderBackendKind::MistralVibeCliAuth,
        vec![with_levels("a", &["low", "high"], None)],
    );
    steps.push(ctrl_o());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    steps.extend(keys(&[ENTER]));
    steps.extend(settle(4));
    let (ran, held) = run(&setup, steps);
    let picker = shown(&ran.pictures[0]);
    assert!(picker.contains("Reasoning: Low"), "{picker}");
    let config = saved(&held.host);
    let mistral = config.providers.expect("providers")[&ProviderId::Mistral].clone();
    let a = &mistral.models.expect("models")["a"];
    assert_eq!(a.reasoning_preference.as_deref(), Some("low"));
    let route = config.active_route.expect("a route");
    assert_eq!(route.model_id, "a");
    assert_eq!(route.reasoning.as_deref(), Some("low"));
}

#[test]
fn a_pick_the_model_no_longer_offers_stays_saved_through_enter() {
    let mut setup = Setup::codex();
    setup.providers["providers"]["openai"] = ubume_json::json!({
        "currentModel": "gpt-5.1-codex",
        "models": {"gpt-5.1-codex": {"reasoningPreference": "xhigh"}}
    });
    let mut steps = settle(2);
    steps.push(ctrl_o());
    steps.extend(settle(3));
    steps.extend(keys(&[ENTER]));
    steps.extend(settle(4));
    let (ran, held) = run(&setup, steps);
    assert_eq!(ran.app.derived.runtime().reasoning_level, "high");
    assert_eq!(picked(&held, "gpt-5.1-codex").as_deref(), Some("xhigh"));
}

/// The model in use is one that only Codex's own list has, and another one is saved as the
/// provider's: only the list shown knows where the check mark belongs.
#[test]
fn the_model_in_use_is_found_in_the_list_shown_not_in_the_built_in_one() {
    let mut setup = Setup::codex();
    let listed = setup.codex_models.as_mut().expect("Codex's list");
    listed["models"][1]["slug"] = "codex-of-my-own".into();
    listed["models"][1]["display_name"] = "Codex of my own".into();
    setup.providers["activeRoute"]["modelId"] = "codex-of-my-own".into();
    setup.providers["providers"]["openai"] = ubume_json::json!({"currentModel": "gpt-5-mini"});
    let mut steps = settle(2);
    steps.push(ctrl_o());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&setup, steps);
    let picker = shown(&ran.pictures[0]);
    let highlighted = row(&picker, "> ");
    assert!(highlighted.contains("Codex of my own"), "{picker}");
    assert!(highlighted.contains('✓'), "{picker}");
}

// ─── Antigravity: one level for a family of models ───────────────────────────────────────

/// One level of `gemini-pro` as Antigravity lists it: a model of its own.
fn variant(level: &str) -> ProviderModel {
    let mut model = app_models::model(&format!("gemini-pro-{level}"));
    model.reasoning_control = Some(ReasoningControl::Levels {
        levels: vec![
            ubume_core::models::codex_model_capabilities::ReasoningEffortCapability {
                id: level.to_string(),
                label: level.to_string(),
                description: None,
            },
        ],
        r#default: level.to_string(),
        transport: ReasoningTransport::Variant,
    });
    model
}

fn antigravity() -> (Arc<FakeRuntime>, Vec<Step>) {
    listing(
        ProviderId::Google,
        ProviderBackendKind::AntigravityCliAuth,
        vec![variant("low"), variant("high")],
    )
}

/// The route is on another model, and Antigravity's table holds `models`.
fn beside_antigravity(current: &str, models: ubume_json::Value) -> Setup {
    let mut setup = Setup::codex();
    // Without the kind, the record would be taken for the old Gemini CLI's.
    setup.providers["providers"]["google"] = ubume_json::json!({
        "backend_kind": "antigravity-cli-auth", "currentModel": current, "models": models
    });
    setup.providers["activeRoute"] = ubume_json::json!({
        "providerId": "google", "modelId": "gemini-other",
        "backendKind": "antigravity-cli-auth"
    });
    setup
}

/// The Antigravity family row as the picker opens on it.
fn family_row(setup: &Setup) -> String {
    let (_, mut steps) = antigravity();
    steps.push(ctrl_o());
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(setup, steps);
    shown(&ran.pictures[0])
}

#[test]
fn an_antigravity_family_starts_with_the_level_chosen_last_in_it() {
    // Only the second name of the family has a pick.
    let one = ubume_json::json!({"gemini-pro-high": {"reasoningPreference": "high"}});
    let picker = family_row(&beside_antigravity("gemini-other", one));
    assert!(picker.contains("Reasoning: High"), "{picker}");
    // An older file has several: the model the provider was last on decides, else the first.
    let both = ubume_json::json!({
        "gemini-pro-low": {"reasoningPreference": "low"},
        "gemini-pro-high": {"reasoningPreference": "high"}
    });
    let picker = family_row(&beside_antigravity("gemini-pro-high", both.clone()));
    assert!(picker.contains("Reasoning: High"), "{picker}");
    let picker = family_row(&beside_antigravity("gemini-other", both));
    assert!(picker.contains("Reasoning: Low"), "{picker}");
    // The same when the picker opens on another model and the user moves to the family.
    let one = ubume_json::json!({"gemini-pro-high": {"reasoningPreference": "high"}});
    let (_, mut steps) = listing(
        ProviderId::Google,
        ProviderBackendKind::AntigravityCliAuth,
        vec![
            app_models::model("gemini-flash"),
            variant("low"),
            variant("high"),
        ],
    );
    steps.push(ctrl_o());
    steps.extend(settle(3));
    steps.extend(keys(&[DOWN]));
    steps.push(Step::Snap);
    let (ran, _held) = run(&beside_antigravity("gemini-other", one), steps);
    let picker = shown(&ran.pictures[0]);
    assert!(picker.contains("Reasoning: High"), "{picker}");
}

// ─── A resumed conversation ──────────────────────────────────────────────────────────────

#[test]
fn after_a_resume_the_commands_speak_of_the_resumed_model() {
    let (_sandbox, host, _server) = machine(&Setup::codex());
    let mut record = app_conversation::seed(&host, "claude");
    record.metadata.provider_id = Some("anthropic".to_string());
    record.metadata.model_id = "claude-budgeted".to_string();
    record.metadata.backend_kind = Some("claude-code-auth".to_string());
    app_conversation::store(&host, "claude")
        .save(&record)
        .expect("saved");
    let mut model = app_models::model("claude-budgeted");
    model.reasoning_control = Some(ReasoningControl::Budget {
        min: 1024,
        max: 32000,
        r#default: 8192,
        auto: true,
        can_disable: true,
    });
    let (_, install) = claude(model);
    let mut steps = settle(10);
    steps.extend(install);
    steps.push(call(|app, cx| {
        let _ = resume_conversation(app, cx, "chat_claude");
    }));
    steps.extend(settle(8));
    steps.extend(typed("/status"));
    steps.extend(typed("/help"));
    steps.extend(typed("/reasoning 8k"));
    let ran = run_script(&host, 100, 30, steps);
    assert_eq!(ran.app.derived.active_route.model_id, "claude-budgeted");
    let said: Vec<String> = notices(&ran.app)
        .into_iter()
        .map(|(_, text)| text)
        .collect();
    for line in [
        "  Reasoning: Default (8,192 tokens)",
        "  Current reasoning: Default (8,192 tokens)",
        "Reasoning level is now 8,000 tokens.",
    ] {
        assert!(
            said.iter().any(|text| text.contains(line)),
            "{line}: {said:?}"
        );
    }
}

#[test]
fn choosing_a_level_of_an_antigravity_family_drops_what_was_picked_for_its_other_names() {
    let mut setup = beside_antigravity(
        "gemini-pro-high",
        ubume_json::json!({
            "gemini-pro-low": {"reasoningPreference": "low"},
            "gemini-pro-high": {"reasoningPreference": "high"}
        }),
    );
    setup.providers["activeRoute"]["modelId"] = "gemini-pro-high".into();
    let (_, mut steps) = antigravity();
    steps.push(ctrl_o());
    steps.extend(settle(3));
    // High to Low.
    steps.extend(keys(&[LEFT, ENTER]));
    steps.extend(settle(4));
    let (_ran, held) = run(&setup, steps);
    let config = saved(&held.host);
    let google = config.providers.expect("providers")[&ProviderId::Google].clone();
    let models = google.models.expect("models");
    let of = |model: &str| models.get(model)?.reasoning_preference.clone();
    assert_eq!(of("gemini-pro-low").as_deref(), Some("low"));
    assert_eq!(of("gemini-pro-high"), None);
}
