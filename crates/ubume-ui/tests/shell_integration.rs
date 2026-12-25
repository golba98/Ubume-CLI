//! The reference's `AppShellIntegration.test.tsx`: real panels inside the overlay shell, with
//! the real composer under them.

mod shell_support;

use shell_support::*;
use ubume_core::codex::codex_auth::CodexAuthState;
use ubume_core::config::settings::HeaderConfig;
use ubume_core::env::{Env, Platform};
use ubume_core::provider_launcher::types::{
    ProviderBackendType, ProviderConfig, ProviderId, ProviderRouteMode,
};
use ubume_core::session::types::UiState;
use ubume_core::version::package_manager::GlobalPackageManager;
use ubume_layout::{Element, render_to_string};
use ubume_term::input::parse_input;
use ubume_testkit::Grid;
use ubume_ui::chrome::app_shell::{AppShellProps, PanelContexts, view as shell_view};
use ubume_ui::panels::model_picker_screen::PickerLayout;
use ubume_ui::panels::provider_picker::{
    LocalBackendStatuses, ProviderPickerProps, ProviderPickerState, view as picker_view,
};
use ubume_ui::panels::update_prompt_panel::{
    UpdatePromptAction, UpdatePromptPanelProps, UpdatePromptPanelState, view as update_view,
};

fn picker_layout(cols: usize, rows: usize, room: &PanelContexts) -> PickerLayout {
    let viewport = viewport(cols, rows);
    PickerLayout {
        layout: Some(viewport.layout()),
        content_width: Some(viewport.content_width),
        panel_layout: None,
        shell_panel_layout: Some(room.panel_layout),
        active_panel_layout: Some(room.active_panel_layout),
        available_rows: Some(room.available_rows),
        app_layout_budget: Some(room.budget),
        no_ascii_logo: false,
    }
}

fn provider(
    id: ProviderId,
    name: &str,
    backend: ProviderBackendType,
    model: &str,
    status: &str,
    active: bool,
) -> ProviderConfig {
    ProviderConfig {
        id,
        display_name: name.to_string(),
        current_model: model.to_string(),
        context_length_label: None,
        context_length_source: None,
        capability_profile: None,
        backend_type: backend,
        route_mode: ProviderRouteMode::InUbume,
        enabled: true,
        status_label: status.to_string(),
        launch_command: None,
        is_default: false,
        is_active_route: active,
        route_unavailable_reason: None,
        route_diagnostics: None,
    }
}

/// The overlay shell around `panel`, drawn as the terminal would show it.
fn draw(
    cols: usize,
    rows: usize,
    workspace: &str,
    composer_rows_override: Option<usize>,
    panel: impl FnOnce(&PanelContexts) -> Element,
) -> String {
    let env = Env::new(Platform::Linux);
    let summary = test_summary();
    let (composer, measured) = ComposerSpec::used().build(cols, rows, &UiState::Idle, 0.0);
    let element = shell_view(
        AppShellProps {
            layout: viewport(cols, rows),
            auth_state: CodexAuthState::Authenticated,
            workspace_label: workspace,
            runtime_summary: Some(&summary),
            header_config: HeaderConfig::default(),
            update_available: None,
            composer,
            composer_rows: composer_rows_override.unwrap_or(measured),
            panel_hint: None,
            theme: theme("purple"),
            env: &env,
        },
        panel,
    );
    let drawn = render_to_string(&element, cols);
    let height = drawn.split('\n').count() as u16;
    Grid::from_ansi(&drawn, cols as u16 + 8, height)
        .text()
        .join("\n")
}

#[test]
fn app_shell_renders_provider_picker_with_all_5_providers_at_normal_standard_size() {
    use ProviderBackendType::*;
    let providers = vec![
        provider(
            ProviderId::Openai,
            "OpenAI",
            OpenaiApiKey,
            "gpt-4",
            "Active",
            true,
        ),
        provider(
            ProviderId::Anthropic,
            "Anthropic",
            AnthropicApiKey,
            "claude-3",
            "Ready",
            false,
        ),
        provider(
            ProviderId::Mistral,
            "Mistral Vibe CLI",
            MistralVibeCliAuth,
            "mistral-medium-3.5",
            "Enabled",
            false,
        ),
        provider(
            ProviderId::Local,
            "Local",
            LocalOpenaiCompatible,
            "llama-3",
            "Ready",
            false,
        ),
        provider(
            ProviderId::Google,
            "Google",
            CodexCliAuth,
            "gemini-3-flash",
            "Ready",
            false,
        ),
    ];
    let statuses = LocalBackendStatuses::default();
    let stripped = draw(100, 21, "test", Some(4), |room| {
        let layout = picker_layout(100, 21, room);
        let props = ProviderPickerProps {
            providers: &providers,
            active_local_backend: ubume_core::provider_launcher::types::LocalBackendId::LmStudio,
            local_backend_statuses: &statuses,
            local_selection_message: None,
            focused: true,
            debug_layout: false,
        };
        let state = ProviderPickerState::new(&props, None, &layout);
        picker_view(&props, &state, theme("purple"), &layout)
    });
    for name in ["OpenAI", "Anthropic", "Mistral Vibe", "Local", "Google"] {
        assert!(stripped.contains(name), "Missing {name}\n{stripped}");
    }
    let runtime = stripped
        .rfind("gpt-5.4 (medium)")
        .expect("runtime metadata renders");
    let chrome = &stripped[runtime.saturating_sub(80)..];
    assert_eq!(count(chrome, "Context:"), 0, "one context row at most");
    assert_eq!(count(chrome, "gpt-5.4 (medium)"), 1, "one runtime row");
}

#[test]
fn canceling_an_install_leaves_the_complete_updater_shell_visible() {
    let props = UpdatePromptPanelProps {
        current_version: "1.0.19",
        latest_version: "1.0.20",
        package_manager: GlobalPackageManager::Npm,
        focused: true,
    };
    let mut state = UpdatePromptPanelState::default();
    let mut starts = 0;
    let mut cancels = 0;
    let mut skips = 0;
    let mut apply = |actions: Vec<UpdatePromptAction>| {
        for action in actions {
            match action {
                UpdatePromptAction::StartUpdate { .. } => starts += 1,
                UpdatePromptAction::CancelUpdate { .. } => cancels += 1,
                UpdatePromptAction::Skip => skips += 1,
                _ => {}
            }
        }
    };
    // Enter starts the install, which never finishes.
    let rendered = state.clone();
    apply(state.input(&rendered, "\r", &parse_input("\r").key, &props));
    apply(state.sync_effects(&props));
    let installing = draw(120, 40, "13-Ubume CLI", Some(4), |_| {
        update_view(&props, &state, theme("purple"))
    });
    assert!(
        installing.contains("Installing Ubume 1.0.20"),
        "{installing}"
    );
    // Escape cancels the install and the question comes back.
    let rendered = state.clone();
    apply(state.input(&rendered, "\u{1b}", &parse_input("\u{1b}").key, &props));
    apply(state.sync_effects(&props));
    let after = draw(120, 40, "13-Ubume CLI", Some(4), |_| {
        update_view(&props, &state, theme("purple"))
    });
    assert_eq!((starts, cancels, skips), (1, 1, 0));
    assert!(after.contains("Ubume v"));
    assert!(after.contains("13-Ubume CLI"));
    assert!(after.contains("Update available: Ubume 1.0.20"));
    assert!(after.contains("Current version: 1.0.19"));
    assert!(after.contains("│ ❯"));
    assert!(after.contains("gpt-5.4 (medium)"));
    assert!(!after.contains("Context:"));
    assert!(!after[after.rfind("Update available").unwrap_or(0)..].contains("Installing Ubume"));
}
