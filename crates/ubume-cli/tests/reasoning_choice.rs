//! Which reasoning level a run gets: the one picked now, else the one last picked for that
//! model, else none at all, so that the provider's own default applies.

mod app_models;
mod app_support;

use app_models::{FakeRuntime, contents, notices, ready, with_levels};
use app_support::{app, host, run_app, saved_config, write};
use ubume_cli::app::App;
use ubume_cli::app::conversation::use_active_conversation::{
    append_conversation_message, save_active_conversation,
};
use ubume_cli::app::models::use_active_model_metadata::current_reasoning_source_label;
use ubume_cli::app::models::use_model_catalog::refresh_model_capabilities;
use ubume_cli::app::models::use_model_picker_model::model_picker;
use ubume_cli::app::models::use_model_selection::{
    set_model_with_notice, set_reasoning_with_notice,
};
use ubume_cli::app::overlays::use_overlay_routing::open_reasoning_picker;
use ubume_cli::app::providers::use_provider_route::handle_provider_action;
use ubume_cli::app::run::prompt_run_prep::{PromptRunLifecycle, prepare_prompt_run};
use ubume_cli::runtime::event_loop::Application;
use ubume_cli::runtime::input::Delivery;
use ubume_core::Host;
use ubume_core::models::reasoning_control::KnownReasoning;
use ubume_core::provider_launcher::types::{ProviderId, ProviderPickerAction};
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::provider_runtime::antigravity::parse_agy_models_output;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderModel};
use ubume_core::workspace::conversation_store::{ConversationMessage, ConversationMessageRole};
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_term::input::parse_input;
use ubume_testkit::{IsolatedEnv, LoopbackResponse, LoopbackServer};

/// A home whose saved provider settings are `providers`.
fn home(providers: &str) -> (IsolatedEnv, Host) {
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let workspace = resolve_workspace_root(&host);
    write(
        &get_provider_workspace_config_file(&host, &workspace, false),
        providers,
    );
    (sandbox, host)
}

const CODEX: ProviderBackendKind = ProviderBackendKind::CodexCliAuth;
const CLAUDE: ProviderBackendKind = ProviderBackendKind::ClaudeCodeAuth;

/// The app started with `args`, with Codex and Claude Code reporting these models.
fn started(
    host: &Host,
    args: &[&str],
    codex: Vec<ProviderModel>,
    claude: Vec<ProviderModel>,
) -> App {
    let mut app = app(host, args);
    for (provider, kind, models) in [
        (ProviderId::Openai, CODEX, codex),
        (ProviderId::Anthropic, CLAUDE, claude),
    ] {
        FakeRuntime::new(provider, kind, models, move |_| Ok(ready(provider, kind)))
            .install(&app.services.registry);
    }
    app.state.registry_nonce.update(|nonce| nonce + 1);
    app.commit();
    run_app(&mut app, |app, cx| {
        refresh_model_capabilities(app, cx, true, false);
    });
    app
}

/// The app with the models of the tests below.
fn usual(host: &Host, args: &[&str]) -> App {
    started(
        host,
        args,
        vec![
            with_levels("gpt-5", &["low", "medium", "high"], Some("medium")),
            with_levels("gpt-5-mini", &["low", "medium"], Some("medium")),
        ],
        vec![
            with_levels("opus", &["low", "medium", "high", "max"], Some("high")),
            with_levels("sonnet", &["low", "medium", "high"], Some("high")),
        ],
    )
}

/// A choice as the versions before saved it: with a level, whether one was picked or not.
const ON_GPT_5: &str = r#"{
  "activeRoute": {"providerId": "openai", "modelId": "gpt-5", "backendKind": "codex-cli-auth", "reasoning": "high"},
  "providers": {"openai": {
    "currentModel": "gpt-5", "currentReasoning": "high",
    "models": {"gpt-5": {"reasoningPreference": "high"}}
  }}
}"#;

fn pick(app: &mut App, level: &'static str) {
    run_app(app, move |app, cx| {
        set_reasoning_with_notice(app, cx, level);
    });
}

fn switch_model(app: &mut App, model: &'static str) {
    run_app(app, move |app, cx| set_model_with_notice(app, cx, model));
}

/// "Use in Ubume" in the provider picker.
fn switch_provider(app: &mut App, provider: ProviderId) {
    run_app(app, move |app, cx| {
        handle_provider_action(app, cx, provider, ProviderPickerAction::UseInUbume, None);
    });
}

/// The level the next prompt would be sent with.
fn level_of_the_next_run(app: &App) -> String {
    prepare_prompt_run(
        app.derived.runtime(),
        &PromptRunLifecycle::default(),
        "Explain the forecast.",
        &app.derived.active_route,
        app.state.provider_workspace_config.get(),
        app.services.host.platform,
    )
    .runtime_for_turn
    .reasoning_level
}

/// The model and level the next prompt would go with.
fn next_run(app: &App) -> (String, String) {
    (
        app.derived.active_route.model_id.clone(),
        level_of_the_next_run(app),
    )
}

fn runs(model: &str, level: &str) -> (String, String) {
    (model.to_string(), level.to_string())
}

#[test]
fn a_level_picked_for_codex_reaches_the_next_run() {
    // The route is saved with a level as soon as a model was picked in Ubume.
    let (_sandbox, host) = home(ON_GPT_5);
    let mut app = usual(&host, &[]);
    assert_eq!(next_run(&app), runs("gpt-5", "high"));
    pick(&mut app, "low");
    assert_eq!(next_run(&app), runs("gpt-5", "low"));
    let route = saved_config(&host).active_route.expect("a route");
    assert_eq!(route.reasoning.as_deref(), Some("low"));
}

#[test]
fn every_model_keeps_the_level_picked_for_it_also_after_a_restart() {
    let (_sandbox, host) = home(ON_GPT_5);
    let mut app = usual(&host, &[]);
    switch_provider(&mut app, ProviderId::Anthropic);
    switch_model(&mut app, "opus");
    // The level of the Codex model is not taken over.
    assert_eq!(next_run(&app), runs("opus", ""));
    pick(&mut app, "max");
    switch_model(&mut app, "sonnet");
    assert_eq!(next_run(&app), runs("sonnet", ""));
    pick(&mut app, "low");
    switch_model(&mut app, "opus");
    assert_eq!(next_run(&app), runs("opus", "max"));
    switch_provider(&mut app, ProviderId::Openai);
    assert_eq!(next_run(&app), runs("gpt-5", "high"));
    switch_model(&mut app, "gpt-5-mini");
    assert_eq!(next_run(&app), runs("gpt-5-mini", ""));
    drop(app);

    let mut app = usual(&host, &[]);
    assert_eq!(next_run(&app), runs("gpt-5-mini", ""));
    switch_model(&mut app, "gpt-5");
    assert_eq!(next_run(&app), runs("gpt-5", "high"));
    switch_provider(&mut app, ProviderId::Anthropic);
    assert_eq!(next_run(&app), runs("opus", "max"));
    switch_model(&mut app, "sonnet");
    assert_eq!(next_run(&app), runs("sonnet", "low"));
    assert!(contents(&app, "error").is_empty());
}

#[test]
fn default_sends_no_level_and_stays_picked() {
    let (_sandbox, host) = home(ON_GPT_5);
    let mut app = usual(&host, &[]);
    pick(&mut app, "");
    assert_eq!(next_run(&app), runs("gpt-5", ""));
    assert_eq!(
        contents(&app, "system").last().map(String::as_str),
        Some("Reasoning level is now Default (Medium).")
    );
    drop(app);
    let mut app = usual(&host, &[]);
    assert_eq!(next_run(&app), runs("gpt-5", ""));
    switch_model(&mut app, "gpt-5-mini");
    switch_model(&mut app, "gpt-5");
    assert_eq!(next_run(&app), runs("gpt-5", ""));
}

#[test]
fn a_level_the_model_no_longer_offers_becomes_the_next_lower_one_and_that_is_said_once() {
    let (_sandbox, host) = home(
        r#"{"activeRoute":{"providerId":"openai","modelId":"gpt-5","backendKind":"codex-cli-auth","reasoning":"xhigh"}}"#,
    );
    let said = "gpt-5 does not offer XHigh reasoning, so High is used.";
    let mut app = usual(&host, &[]);
    assert_eq!(next_run(&app), runs("gpt-5", "high"));
    assert_eq!(contents(&app, "system"), [said]);
    run_app(&mut app, |app, cx| {
        refresh_model_capabilities(app, cx, true, false);
    });
    assert_eq!(contents(&app, "system"), [said]);
    let route = saved_config(&host).active_route.expect("a route");
    assert_eq!(route.reasoning.as_deref(), Some("xhigh"));
}

#[test]
fn a_level_on_the_command_line_counts_until_one_is_picked() {
    let (_sandbox, host) = home(ON_GPT_5);
    let args = ["-c", "model_reasoning_effort=low"];
    let mut app = usual(&host, &args);
    assert_eq!(next_run(&app), runs("gpt-5", "low"));
    switch_model(&mut app, "gpt-5-mini");
    // It is part of Codex's configuration, so it also counts where nothing was picked.
    assert_eq!(next_run(&app), runs("gpt-5-mini", "low"));
    switch_model(&mut app, "gpt-5");
    assert_eq!(next_run(&app), runs("gpt-5", "high"));
    switch_model(&mut app, "gpt-5-mini");
    drop(app);
    let mut app = usual(&host, &args);
    pick(&mut app, "medium");
    assert_eq!(next_run(&app), runs("gpt-5-mini", "medium"));
    drop(app);
    // It was never saved.
    let mut app = usual(&host, &[]);
    assert_eq!(next_run(&app), runs("gpt-5-mini", "medium"));
    switch_model(&mut app, "gpt-5");
    assert_eq!(next_run(&app), runs("gpt-5", "high"));
}

#[test]
fn a_model_on_the_command_line_has_its_own_level() {
    let (_sandbox, host) = home(ON_GPT_5);
    let mut app = usual(&host, &["--model", "gpt-5-mini"]);
    assert_eq!(next_run(&app), runs("gpt-5-mini", ""));
    pick(&mut app, "low");
    assert_eq!(next_run(&app), runs("gpt-5-mini", "low"));
    drop(app);
    // The workspace's model did not change with it.
    let app = usual(&host, &[]);
    assert_eq!(next_run(&app), runs("gpt-5", "high"));
    drop(app);
    let app = usual(&host, &["--model", "gpt-5-mini"]);
    assert_eq!(next_run(&app), runs("gpt-5-mini", "low"));
}

#[test]
fn codex_without_a_pick_gets_what_its_own_configuration_says() {
    let (_sandbox, host) = home("{}");
    write(
        &format!("{}/config.toml", host.env.get("CODEX_HOME").expect("set")),
        "model = \"gpt-5\"\nmodel_reasoning_effort = \"low\"\n",
    );
    let mut app = usual(&host, &[]);
    assert_eq!(next_run(&app), runs("gpt-5", "low"));
    switch_provider(&mut app, ProviderId::Anthropic);
    switch_model(&mut app, "opus");
    // It says nothing about Claude.
    assert_eq!(next_run(&app), runs("opus", ""));
}

#[test]
fn default_is_named_after_the_level_in_codexs_own_configuration() {
    let (_sandbox, host) = home(ON_GPT_5);
    write(
        &format!("{}/config.toml", host.env.get("CODEX_HOME").expect("set")),
        "model_reasoning_effort = \"high\"\n",
    );
    let mut app = usual(&host, &[]);
    pick(&mut app, "low");
    assert_eq!(next_run(&app), runs("gpt-5", "low"));
    pick(&mut app, "");
    assert_eq!(next_run(&app), runs("gpt-5", "high"));
    assert_eq!(app.derived.picked_reasoning, "");
    assert_eq!(
        contents(&app, "system").last().map(String::as_str),
        Some("Reasoning level is now Default (High).")
    );
    // The picker says the same: Default is picked, and what it stands for depends on the model.
    let picker = model_picker(&app);
    assert_eq!(picker.current_reasoning, "");
    let default_of = |name: &str| {
        let row = picker.models.iter().find(|row| row.model == name);
        KnownReasoning::from(row).label("")
    };
    assert_eq!(default_of("gpt-5"), "Default (High)");
    assert_eq!(default_of("gpt-5-mini"), "Default (Medium)");
    switch_model(&mut app, "gpt-5-mini");
    assert_eq!(next_run(&app), runs("gpt-5-mini", "medium"));
    assert!(contents(&app, "error").is_empty());
}

#[test]
fn a_level_the_claude_api_would_not_be_sent_is_not_shown() {
    let (_sandbox, mut host) = home(
        r#"{"activeRoute":{"providerId":"anthropic","modelId":"claude-custom","backendKind":"claude-code-auth"},
            "providers":{"anthropic":{"models":{"claude-custom":{"reasoningPreference":"high"}}}}}"#,
    );
    host.env.set("ANTHROPIC_API_KEY", "test-key");
    let mut app = usual(&host, &[]);
    assert_eq!(app.derived.picked_reasoning, "high");
    assert_eq!(next_run(&app), runs("claude-custom", ""));
    assert_eq!(current_reasoning_source_label(&app), "From Anthropic's API");
    // Nothing is said while nothing is known: the list may still be on its way.
    assert!(contents(&app, "system").is_empty());
    run_app(&mut app, open_reasoning_picker);
    assert_eq!(
        contents(&app, "system").last().map(String::as_str),
        Some(
            "Anthropic's API has not said which reasoning levels claude-custom offers, so its default is used."
        )
    );
}

/// The level the open chat is saved with.
fn saved_level(app: &App) -> Option<String> {
    let chat = app.state.active_conversation.as_ref().expect("a chat");
    chat.metadata.reasoning.clone()
}

fn say(app: &mut App, content: &str) {
    let message = ConversationMessage {
        generation_metadata: None,
        role: ConversationMessageRole::User,
        content: content.to_string(),
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    };
    run_app(app, move |app, cx| {
        append_conversation_message(app, cx, message);
    });
}

#[test]
fn a_chat_saves_the_level_that_was_picked_and_no_other() {
    let (_sandbox, host) = home("{}");
    write(
        &format!("{}/config.toml", host.env.get("CODEX_HOME").expect("set")),
        "model = \"gpt-5\"\nmodel_reasoning_effort = \"low\"\n",
    );
    let mut app = usual(&host, &[]);
    say(&mut app, "Explain the forecast.");
    assert_eq!(next_run(&app), runs("gpt-5", "low"));
    assert_eq!(saved_level(&app), None, "inherited, not picked");
    pick(&mut app, "high");
    save_active_conversation(&mut app);
    assert_eq!(saved_level(&app).as_deref(), Some("high"));
    pick(&mut app, "");
    save_active_conversation(&mut app);
    assert_eq!(saved_level(&app), None, "Default takes it out again");
    // A level the model lacks is kept as picked, not as lowered.
    pick(&mut app, "medium");
    switch_model(&mut app, "gpt-5-mini");
    pick(&mut app, "low");
    save_active_conversation(&mut app);
    assert_eq!(saved_level(&app).as_deref(), Some("low"));
}

/// An LM Studio with one loaded model. It is a server rather than a `FakeRuntime`, because
/// "Use in Ubume" asks the server itself and no runtime.
fn lm_studio() -> LoopbackServer {
    let listed = ubume_json::json!({"models": [{
        "type": "llm",
        "key": "gpt-oss",
        "max_context_length": 8192,
        "loaded_instances": [{"id": "gpt-oss", "config": {"context_length": 8192}}]
    }]});
    let served = ubume_json::json!({"data": [{"id": "gpt-oss"}]});
    LoopbackServer::start(move |request| match request.path.as_str() {
        "/api/v1/models" => LoopbackResponse::json(200, &listed),
        "/v1/models" => LoopbackResponse::json(200, &served),
        _ => LoopbackResponse::text(404, "not found"),
    })
}

/// The app with every provider reporting levels of its own. Codexa Native reports none.
fn every_provider(host: &Host) -> App {
    let mut app = usual(host, &[]);
    let antigravity = parse_agy_models_output(
        "gemini-3-pro-low    Gemini 3 Pro (Low)\ngemini-3-pro-high   Gemini 3 Pro (High)\n",
    );
    let others = [
        (
            ProviderId::Google,
            ProviderBackendKind::AntigravityCliAuth,
            antigravity,
        ),
        (
            ProviderId::Mistral,
            ProviderBackendKind::MistralVibeCliAuth,
            vec![with_levels(
                "devstral",
                &["off", "low", "high"],
                Some("high"),
            )],
        ),
        (
            ProviderId::CodexaNative,
            ProviderBackendKind::CodexaNativePytorch,
            vec![app_models::model("codexa-small")],
        ),
    ];
    for (provider, kind, models) in others {
        FakeRuntime::new(provider, kind, models, move |_| Ok(ready(provider, kind)))
            .install(&app.services.registry);
    }
    app.state.registry_nonce.update(|nonce| nonce + 1);
    app.commit();
    app
}

#[test]
fn every_provider_keeps_its_own_level_there_and_back() {
    use ProviderId::{Anthropic, CodexaNative, Google, Local, Mistral, Openai};
    let server = lm_studio();
    let (_sandbox, host) = home(&format!(
        r#"{{"providers":{{"local":{{"localBackend":"lm-studio","baseUrl":"{}/v1",
            "models":{{"gpt-oss":{{"supportsReasoningEffort":true}}}}}}}}}}"#,
        server.url()
    ));
    // Without it Codex starts on a model the fake list does not have, and says so.
    write(
        &format!("{}/config.toml", host.env.get("CODEX_HOME").expect("set")),
        "model = \"gpt-5\"\n",
    );
    // Each provider with the model chosen there, the level then picked and the model that
    // runs after that. Codexa Native offers none to pick. Antigravity's level is part of the
    // model's name: the first run goes to the chosen name with nothing beside it, and picking
    // another level changes the model.
    let providers = [
        (Openai, "gpt-5", Some("high"), "gpt-5"),
        (Anthropic, "opus", Some("max"), "opus"),
        (Google, "gemini-3-pro-high", Some("low"), "gemini-3-pro-low"),
        (Mistral, "devstral", Some("off"), "devstral"),
        (Local, "gpt-oss", Some("medium"), "gpt-oss"),
        (CodexaNative, "codexa-small", None, "codexa-small"),
    ];

    let mut app = every_provider(&host);
    for (provider, model, level, picked_model) in providers {
        switch_provider(&mut app, provider);
        // Chosen, not only started with, so that it is the provider's saved model.
        switch_model(&mut app, model);
        assert_eq!(app.derived.active_route.provider_id, provider);
        // Nothing is carried over from the provider before.
        assert_eq!(next_run(&app), runs(model, ""), "{provider:?}");
        if let Some(level) = level {
            pick(&mut app, level);
        }
        assert_eq!(
            next_run(&app),
            runs(picked_model, level.unwrap_or_default()),
            "{provider:?}"
        );
    }

    let there_and_back = |app: &mut App| {
        for (provider, _, level, model) in providers.iter().rev().chain(&providers) {
            switch_provider(app, *provider);
            assert_eq!(app.derived.active_route.provider_id, *provider);
            assert_eq!(
                next_run(app),
                runs(model, level.unwrap_or_default()),
                "{provider:?}"
            );
        }
        let said = contents(app, "system");
        assert!(
            !said.iter().any(|text| text.contains("does not offer")),
            "{said:?}"
        );
        assert_eq!(contents(app, "error"), Vec::<String>::new());
    };
    there_and_back(&mut app);
    drop(app);
    there_and_back(&mut every_provider(&host));
}

const DATED: &str = "claude-sonnet-4-6-20250929";

/// Anthropic's API, listing `models`, or failing to when there is none to give.
fn claude_api(models: Option<&'static [&'static str]>) -> LoopbackServer {
    LoopbackServer::start(move |request| {
        if request.path.starts_with("/v1/messages") {
            let reply = ubume_json::json!({"content": [{"type": "text", "text": "Fine."}]});
            return LoopbackResponse::json(200, &reply);
        }
        let Some(models) = models else {
            return LoopbackResponse::text(500, "no list");
        };
        let levels = ubume_json::json!({
            "supported": true,
            "low": {"supported": true}, "medium": {"supported": true}, "high": {"supported": true}
        });
        let data: Vec<_> = models
            .iter()
            .map(|id| ubume_json::json!({"id": id, "capabilities": {"effort": levels}}))
            .collect();
        LoopbackResponse::json(200, &ubume_json::json!({"data": data, "has_more": false}))
    })
}

/// Sends a prompt as typing it and pressing Enter does.
fn send(app: &mut App, prompt: &'static str) {
    for text in [prompt, "\r"] {
        run_app(app, move |app, cx| {
            let key = Delivery::Input {
                text: text.to_string(),
                key: parse_input(text),
            };
            app.input(cx, vec![Delivery::Chunk(text.to_string()), key]);
        });
    }
}

#[test]
fn the_claude_api_is_sent_the_level_that_is_shown() {
    for (list, sent) in [
        (None, 0),
        (Some(&["claude-opus-5-6"][..]), 0),
        (Some(&[DATED][..]), 0),
        (Some(&["claude-sonnet-4-6"][..]), 1),
    ] {
        let server = claude_api(list);
        let (_sandbox, mut host) = home(
            r#"{"activeRoute":{"providerId":"anthropic","modelId":"claude-sonnet-4-6","backendKind":"claude-code-auth"},
                "providers":{"anthropic":{"models":{"claude-sonnet-4-6":{"reasoningPreference":"high"}}}}}"#,
        );
        host.env.set("ANTHROPIC_API_KEY", "test-key");
        host.env.set("ANTHROPIC_BASE_URL", server.url());
        let mut app = app(&host, &[]);
        send(&mut app, "Explain the forecast.");
        let shown = app.derived.runtime().reasoning_level.clone();
        let requests: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|request| request.path.starts_with("/v1/messages"))
            .collect();
        // A list the API gave in full and without the model says that it cannot be had.
        assert!(requests.len() >= sent, "{list:?}: {:?}", notices(&app));
        for request in requests {
            let level = request.json()["output_config"]["effort"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            assert_eq!(level, shown, "{list:?}");
        }
        assert_eq!(shown, if sent == 1 { "high" } else { "" }, "{list:?}");
    }
}

#[test]
fn reasoning_for_the_claude_api_without_a_list_does_not_claim_a_level() {
    let server = claude_api(None);
    let (_sandbox, mut host) = home(
        r#"{"activeRoute":{"providerId":"anthropic","modelId":"claude-sonnet-4-6","backendKind":"claude-code-auth"}}"#,
    );
    host.env.set("ANTHROPIC_API_KEY", "test-key");
    host.env.set("ANTHROPIC_BASE_URL", server.url());
    let mut app = app(&host, &[]);
    pick(&mut app, "high");
    assert_eq!(app.derived.runtime().reasoning_level, "");
    assert_eq!(
        notices(&app).last().map(|notice| notice.2.as_str()),
        Some(
            "Anthropic's API has not said which reasoning levels claude-sonnet-4-6 offers, so its default is used."
        )
    );
}

#[test]
fn a_claude_model_only_the_table_knows_shows_the_level_it_is_started_with() {
    let (_sandbox, host) = home(
        r#"{"activeRoute":{"providerId":"anthropic","modelId":"claude-sonnet-4-6","backendKind":"claude-code-auth","reasoning":"xhigh"}}"#,
    );
    let app = usual(&host, &[]);
    assert_eq!(next_run(&app), runs("claude-sonnet-4-6", "high"));
}
