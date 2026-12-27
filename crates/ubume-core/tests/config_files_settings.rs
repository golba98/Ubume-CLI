//! Replays `parity/core/config_files_settings.ts` (reading and writing settings in memory)
//! and ports the in-memory cases of `src/config/persistence.test.ts`.

use serde::Deserialize;
use ubume_core::Platform;
use ubume_core::config::layered_config::merge_runtime_into_toml_config;
use ubume_core::config::persistence::{
    AppSettings, AuthSettings, DEFAULT_UPDATE_CHECK_SETTINGS, UiSettings, UpdateCheckSettings,
    extract_legacy_runtime, get_default_settings, parse_settings_data, serialize_settings,
};
use ubume_core::config::runtime_config::{
    NetworkAccess, Personality, RuntimeConfig, default_runtime_config,
};
use ubume_core::config::settings::{
    AuthPreference, HeaderConfig, Mode, StartupHeaderMiddleLine, StartupLogoRendering,
    StartupLogoStyle, WorkspaceDisplayMode,
};
use ubume_json::{Object, Value, json};
use ubume_testkit::{Report, load_golden, reference_reasoning};

#[derive(Deserialize)]
struct Case {
    data: String,
    parsed: String,
    serialized: String,
    legacy: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    defaults: String,
    default_update_check: String,
    cases: Vec<Case>,
}

fn to_json(settings: &AppSettings) -> String {
    ubume_json::to_string(settings).unwrap()
}

#[test]
fn settings_are_read_and_serialized_as_the_reference_does() {
    let golden: Golden = load_golden("core", "config_files_settings.json");
    let mut report = Report::default();
    report.check(
        || "defaults".to_string(),
        to_json(&get_default_settings()),
        golden.defaults.clone(),
    );
    // The reference's constant has no skipped version at all; ours holds `None`.
    let update_check = ubume_json::to_value(&DEFAULT_UPDATE_CHECK_SETTINGS).unwrap();
    let mut expected = ubume_json::parse(&golden.default_update_check).unwrap();
    expected["skippedUpdateVersion"] = Value::Null;
    report.check(
        || "update-check defaults".to_string(),
        ubume_json::stringify(&update_check),
        ubume_json::stringify(&expected),
    );
    for (index, case) in golden.cases.iter().enumerate() {
        let data = ubume_json::parse(&case.data).unwrap();
        let settings = parse_settings_data(&data);
        report.check(
            || format!("case {index} parsed from {}", case.data),
            to_json(&settings),
            case.parsed.clone(),
        );
        report.check(
            || format!("case {index} serialized from {}", case.data),
            ubume_json::stringify(&Value::Object(serialize_settings(&settings))),
            case.serialized.clone(),
        );
        // The settings deserialize from their own JSON unchanged.
        let again: AppSettings = ubume_json::from_str(&case.parsed).unwrap();
        report.check(|| format!("case {index} read back"), &again, &settings);
        let legacy = extract_legacy_runtime(&data, Platform::Darwin).map(|runtime| {
            runtime.map(|mut config| {
                config.reasoning_level = reference_reasoning(&config.reasoning_level);
                ubume_json::to_value(&config).unwrap()
            })
        });
        let want = match case.legacy.get("runtime") {
            Some(Value::Null) => Ok(None),
            Some(runtime) => Ok(Some(runtime.clone())),
            None => Err(()),
        };
        report.check(
            || format!("case {index} legacy runtime from {}", case.data),
            legacy.map_err(|_| ()),
            want,
        );
    }
    report.finish("config_files_settings");
}

#[test]
fn extracts_legacy_flat_runtime_settings_for_migration() {
    let runtime = extract_legacy_runtime(
        &json!({
            "backend": "codex-subprocess",
            "model": "gpt-5.4-mini",
            "mode": "suggest",
            "reasoning_level": "medium",
        }),
        Platform::Darwin,
    )
    .unwrap()
    .unwrap();
    assert_eq!(runtime.model, "gpt-5.4-mini");
    assert_eq!(runtime.mode, Mode::Suggest);
    assert_eq!(runtime.reasoning_level, "medium");
}

#[test]
fn keeps_ui_and_auth_settings_separate_from_runtime_persistence() {
    let initial = AppSettings {
        ui: UiSettings {
            layout_style: "gemini-shell".into(),
            theme: "purple".into(),
            startup_logo_style: StartupLogoStyle::Minimal,
            startup_animation: false,
            startup_header_middle_line: StartupHeaderMiddleLine::Provider,
            startup_logo_rendering: StartupLogoRendering::Auto,
            workspace_display_mode: WorkspaceDisplayMode::Simple,
            terminal_title_mode: WorkspaceDisplayMode::Name,
            show_busy_loader: false,
            custom_theme: Some(json!({"text": "#fff"})),
        },
        auth: AuthSettings {
            preference: AuthPreference::RunnerManaged,
        },
        header: HeaderConfig {
            show_brand: true,
            show_workspace: true,
            show_provider: true,
            show_model: true,
            show_reasoning: false,
            show_context: false,
            show_auth_status: false,
        },
        update_check: UpdateCheckSettings {
            enabled: true,
            interval_hours: 6.0,
            skipped_update_version: None,
        },
    };
    let serialized = serialize_settings(&initial);
    let parsed = parse_settings_data(&Value::Object(serialized.clone()));
    assert!(!serialized.contains_key("runtime"));
    assert_eq!(parsed.ui.theme, "purple");
    assert_eq!(parsed.ui.startup_logo_style, StartupLogoStyle::Minimal);
    assert!(!parsed.ui.startup_animation);
    assert_eq!(
        parsed.ui.workspace_display_mode,
        WorkspaceDisplayMode::Simple
    );
    assert_eq!(parsed.ui.terminal_title_mode, WorkspaceDisplayMode::Name);
    assert!(!parsed.ui.show_busy_loader);
    assert_eq!(parsed.auth.preference, AuthPreference::RunnerManaged);
}

#[test]
fn startup_logo_style_round_trips_snake_case_and_survives_legacy_configurations() {
    let legacy = parse_settings_data(&json!({
        "ui": {
            "layout_style": "gemini-shell",
            "theme": "purple",
            "workspace_display_mode": "dir",
            "terminal_title_mode": "dir",
            "show_busy_loader": true,
        },
    }));
    assert_eq!(legacy.ui.startup_logo_style, StartupLogoStyle::Normal);

    let snake_case = parse_settings_data(&json!({"ui": {"startup_logo_style": "simple"}}));
    assert_eq!(snake_case.ui.startup_logo_style, StartupLogoStyle::Simple);

    assert_eq!(
        parse_settings_data(&json!({"ui": {"startup_logo_style": "hologram"}}))
            .ui
            .startup_logo_style,
        StartupLogoStyle::Normal
    );
    assert_eq!(
        parse_settings_data(&json!({"ui": {"startup_logo_style": 42}}))
            .ui
            .startup_logo_style,
        StartupLogoStyle::Normal
    );

    let serialized = serialize_settings(&snake_case);
    assert_eq!(serialized["ui"]["startup_logo_style"], "simple");

    let animation_on = parse_settings_data(&json!({"ui": {"startup_animation": true}}));
    assert!(animation_on.ui.startup_animation);
    assert!(
        legacy.ui.startup_animation,
        "legacy files default to enabled"
    );
    assert!(
        parse_settings_data(&json!({"ui": {"startup_animation": "yes"}}))
            .ui
            .startup_animation,
        "corrupt values fall back to the enabled default"
    );
    assert_eq!(
        serialize_settings(&animation_on)["ui"]["startup_animation"],
        true
    );
}

#[test]
fn falls_back_to_defaults_for_missing_ui_or_auth_preferences() {
    let parsed = parse_settings_data(&json!({}));
    let defaults = get_default_settings();
    assert_eq!(parsed.ui.layout_style, defaults.ui.layout_style);
    assert_eq!(parsed.ui.theme, defaults.ui.theme);
    assert_eq!(parsed.ui.startup_logo_style, defaults.ui.startup_logo_style);
    assert_eq!(
        parsed.ui.workspace_display_mode,
        defaults.ui.workspace_display_mode
    );
    assert_eq!(
        parsed.ui.terminal_title_mode,
        defaults.ui.terminal_title_mode
    );
    assert_eq!(parsed.ui.show_busy_loader, defaults.ui.show_busy_loader);
    assert_eq!(parsed.auth.preference, defaults.auth.preference);
}

#[test]
fn maps_legacy_directory_display_settings_into_workspace_display_mode() {
    assert_eq!(
        parse_settings_data(&json!({"directory_display_mode": "normal"}))
            .ui
            .workspace_display_mode,
        WorkspaceDisplayMode::Dir
    );
    assert_eq!(
        parse_settings_data(&json!({"directoryDisplayMode": "simple"}))
            .ui
            .workspace_display_mode,
        WorkspaceDisplayMode::Simple
    );
}

#[test]
fn parses_workspace_display_and_busy_loader_from_camel_and_snake_case() {
    assert_eq!(
        parse_settings_data(&json!({
            "workspace_display_mode": "name",
            "terminal_title_mode": "simple",
            "show_busy_loader": false,
        }))
        .ui
        .workspace_display_mode,
        WorkspaceDisplayMode::Name
    );
    assert!(
        parse_settings_data(&json!({
            "workspaceDisplayMode": "dir",
            "terminalTitleMode": "name",
            "showBusyLoader": true,
        }))
        .ui
        .show_busy_loader
    );
    assert_eq!(
        parse_settings_data(&json!({"terminalTitleMode": "name"}))
            .ui
            .terminal_title_mode,
        WorkspaceDisplayMode::Name
    );
}

#[test]
fn merges_legacy_runtime_fields_into_toml_without_overwriting_existing_values() {
    let mut runtime: RuntimeConfig = default_runtime_config();
    runtime.model = "gpt-5.4-mini".into();
    runtime.mode = Mode::FullAuto;
    runtime.policy.network_access = NetworkAccess::Enabled;
    runtime.policy.writable_roots = vec!["C:\\safe".into()];
    runtime.policy.personality = Personality::Pragmatic;
    let current: Object = match json!({"model": "gpt-5.4", "ubume": {"mode": "suggest"}}) {
        Value::Object(object) => object,
        _ => unreachable!(),
    };
    let merged = merge_runtime_into_toml_config(&current, &runtime);
    assert_eq!(merged["model"], "gpt-5.4");
    assert_eq!(merged["ubume"], json!({"mode": "suggest"}));
    assert_eq!(
        merged["sandbox_workspace_write"],
        json!({"network_access": true, "writable_roots": ["C:\\safe"]})
    );
    assert_eq!(merged["personality"], "pragmatic");
}

#[test]
fn normalizes_update_check_settings_and_header_options_robustly() {
    let parsed = parse_settings_data(&json!({
        "update_check": {
            "enabled": false,
            "interval_hours": -1,
            "skipped_update_version": "v1.2.3",
        },
        "header": {"show_brand": false, "show_model": true, "show_context": true},
    }));
    assert!(!parsed.update_check.enabled);
    assert_eq!(parsed.update_check.interval_hours, 6.0);
    assert_eq!(
        parsed.update_check.skipped_update_version.as_deref(),
        Some("v1.2.3")
    );
    assert!(!parsed.header.show_brand);
    assert!(parsed.header.show_model);
    assert!(parsed.header.show_context);
    assert!(parsed.header.show_workspace);
}

#[test]
fn load_settings_recovers_safely_from_corrupt_json() {
    assert_eq!(
        parse_settings_data(&json!("INVALID_JSON_STRING")),
        get_default_settings()
    );
}

#[test]
fn startup_header_and_renderer_choices_survive_serialization_and_safely_migrate_old_files() {
    let defaults = parse_settings_data(&json!({}));
    assert_eq!(
        defaults.ui.startup_header_middle_line,
        StartupHeaderMiddleLine::Provider
    );
    assert_eq!(
        defaults.ui.startup_logo_rendering,
        StartupLogoRendering::Auto
    );
    for middle in ["provider", "model", "provider-model", "usage", "hidden"] {
        for rendering in ["auto", "kitty", "iterm2", "sixel", "solid"] {
            let parsed = parse_settings_data(&json!({
                "ui": {
                    "startup_header_middle_line": middle,
                    "startup_logo_rendering": rendering,
                    "theme": "purple",
                    "startup_logo_style": "simple",
                    "startup_animation": false,
                },
            }));
            let restarted = parse_settings_data(&Value::Object(serialize_settings(&parsed)));
            assert_eq!(restarted.ui.startup_header_middle_line.id(), middle);
            assert_eq!(restarted.ui.startup_logo_rendering.id(), rendering);
            assert_eq!(restarted.ui.theme, "purple");
            assert_eq!(restarted.ui.startup_logo_style, StartupLogoStyle::Simple);
            assert!(!restarted.ui.startup_animation);
        }
    }
    for value in [
        json!(null),
        json!(123),
        json!("old-mode"),
        json!({}),
        json!(false),
    ] {
        let invalid = parse_settings_data(&json!({
            "ui": {"startupHeaderMiddleLine": value, "startupLogoRendering": value},
        }));
        assert_eq!(
            invalid.ui.startup_header_middle_line,
            StartupHeaderMiddleLine::Provider
        );
        assert_eq!(
            invalid.ui.startup_logo_rendering,
            StartupLogoRendering::Auto
        );
    }
}
