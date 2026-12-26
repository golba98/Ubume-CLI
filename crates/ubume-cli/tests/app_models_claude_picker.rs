//! The models the picker lists for Claude: the one in use is added when no list has it, and
//! only when the route in use is Claude's.

mod app_support;

use app_support::{app, prepared};
use ubume_cli::app::models::use_model_picker_model::{ModelPicker, model_picker};
use ubume_cli::runtime::event_loop::Application;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceConfig};

/// The picker opened for Claude with `config` saved, and the models Claude's own list holds.
fn claude_picker(config: &str) -> (ModelPicker, Vec<String>) {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let config: ProviderWorkspaceConfig = ubume_json::from_str(config).expect("a saved config");
    app.state.provider_workspace_config.set(config);
    app.state
        .pending_route_provider_id
        .set(Some(ProviderId::Anthropic));
    app.commit();
    let listed = app
        .services
        .registry
        .discover_provider_models(ProviderId::Anthropic, None)
        .into_result()
        .models
        .into_iter()
        .map(|model| model.model_id)
        .collect();
    (model_picker(&app), listed)
}

fn names(picker: &ModelPicker) -> Vec<String> {
    picker
        .models
        .iter()
        .map(|entry| entry.model.clone())
        .collect()
}

#[test]
fn another_providers_model_is_not_listed_as_claudes() {
    for model in ["o3", "gpt-5", "Vibe default"] {
        let (picker, listed) = claude_picker(&format!(
            r#"{{"activeRoute":{{"providerId":"openai","modelId":"{model}","backendKind":"codex-cli-auth"}}}}"#
        ));
        assert_eq!(picker.provider_id, ProviderId::Anthropic);
        assert!(!listed.is_empty());
        assert_eq!(names(&picker), listed, "{model} in use");
    }
}

#[test]
fn a_claude_model_in_use_that_no_list_has_is_shown_as_in_use() {
    let name = "claude-opus-4-1-20250805";
    let (picker, listed) = claude_picker(&format!(
        r#"{{"activeRoute":{{"providerId":"anthropic","modelId":"{name}","backendKind":"claude-code-auth"}},
            "providers":{{"anthropic":{{"currentModel":"{name}"}}}}}}"#
    ));
    assert!(!listed.iter().any(|model| model == name));
    assert_eq!(
        names(&picker).iter().filter(|model| *model == name).count(),
        1
    );
    assert_eq!(picker.current_model, name);
}
