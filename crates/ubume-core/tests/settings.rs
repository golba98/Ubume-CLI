//! Replays the settings goldens dumped from the reference by `parity/core/settings.ts`.

use serde::Deserialize;
use ubume_core::config::runtime_types::{
    ApprovalPolicy, NetworkAccess, Personality, RuntimeConfig, SandboxMode, ServiceTier,
};
use ubume_core::config::settings::*;
use ubume_json::Value;
use ubume_testkit::{BUILT_IN_REASONING, Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StringCase {
    text: String,
    mode_label: String,
    mode_command: Option<String>,
    backend_label: String,
    reasoning_label: String,
    auth_label: String,
    theme_label: String,
    logo_style_label: String,
    busy_loader: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValueCase {
    value: Value,
    logo_style: String,
    animation: bool,
    middle_line: String,
    rendering: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rotating {
    mode: String,
    plan_mode: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RotationCase {
    mode: String,
    plan_mode: bool,
    next: String,
    rotating: Rotating,
}

#[derive(Deserialize)]
struct TokenCase {
    chars: usize,
    tokens: usize,
}

#[derive(Deserialize)]
struct Golden {
    constants: Value,
    strings: Vec<StringCase>,
    values: Vec<ValueCase>,
    rotation: Vec<RotationCase>,
    tokens: Vec<TokenCase>,
}

/// A list of `{id, label, description?}` objects as the reference declares it.
fn choices(value: &Value, id_key: &str) -> Vec<(String, String, Option<String>)> {
    let text = |item: &Value, key: &str| item.get(key).and_then(Value::as_str).map(str::to_string);
    value
        .as_array()
        .expect("a list of choices")
        .iter()
        .map(|item| {
            (
                text(item, id_key).unwrap(),
                text(item, "label").unwrap(),
                text(item, "description"),
            )
        })
        .collect()
}

fn labeled(
    pairs: impl IntoIterator<Item = (&'static str, &'static str)>,
) -> Vec<(String, String, Option<String>)> {
    pairs
        .into_iter()
        .map(|(id, label)| (id.to_string(), label.to_string(), None))
        .collect()
}

fn described(
    items: impl IntoIterator<Item = (&'static str, &'static str, &'static str)>,
) -> Vec<(String, String, Option<String>)> {
    items
        .into_iter()
        .map(|(id, label, description)| {
            (
                id.to_string(),
                label.to_string(),
                Some(description.to_string()),
            )
        })
        .collect()
}

#[test]
fn settings_match_the_reference() {
    let golden: Golden = load_golden("core", "settings.json");
    let mut report = Report::default();
    let constants = &golden.constants;
    let text = |key: &str| {
        constants[key]
            .as_str()
            .unwrap_or_else(|| panic!("{key} is text"))
            .to_string()
    };

    report.check(|| "app name".into(), APP_NAME, text("appName").as_str());
    report.check(
        || "app version".into(),
        APP_VERSION,
        text("appVersion").as_str(),
    );
    report.check(
        || "default backend".into(),
        DEFAULT_BACKEND,
        text("defaultBackend").as_str(),
    );
    report.check(
        || "default model".into(),
        DEFAULT_MODEL,
        text("defaultModel").as_str(),
    );
    report.check(
        || "default mode".into(),
        Mode::DEFAULT.id(),
        text("defaultMode").as_str(),
    );
    // The reference falls back to `high`. Ubume leaves the level to the provider.
    assert_eq!(DEFAULT_REASONING_LEVEL, "");
    report.check(
        || "default reasoning".into(),
        BUILT_IN_REASONING,
        text("defaultReasoningLevel").as_str(),
    );
    report.check(
        || "default layout style".into(),
        DEFAULT_LAYOUT_STYLE,
        text("defaultLayoutStyle").as_str(),
    );
    report.check(
        || "default theme".into(),
        DEFAULT_THEME,
        text("defaultTheme").as_str(),
    );
    report.check(
        || "default auth".into(),
        AuthPreference::DEFAULT.id(),
        text("defaultAuthPreference").as_str(),
    );
    report.check(
        || "default logo style".into(),
        StartupLogoStyle::DEFAULT.id(),
        text("defaultStartupLogoStyle").as_str(),
    );
    report.check(
        || "busy loader default".into(),
        Some(DEFAULT_SHOW_BUSY_LOADER),
        constants["defaultShowBusyLoader"].as_bool(),
    );
    report.check(
        || "animation default".into(),
        Some(DEFAULT_STARTUP_ANIMATION),
        constants["defaultStartupAnimation"].as_bool(),
    );
    report.check(
        || "max chat lines".into(),
        Some(MAX_CHAT_LINES as u64),
        constants["maxChatLines"].as_u64(),
    );
    report.check(
        || "mode help".into(),
        format_mode_command_help(),
        text("modeCommandHelp").as_str(),
    );

    report.check(
        || "backends".into(),
        described(
            AVAILABLE_BACKENDS.map(|backend| (backend.id, backend.label, backend.description)),
        ),
        choices(&constants["backends"], "id"),
    );
    report.check(
        || "fallback models".into(),
        LEGACY_FALLBACK_MODELS.map(Value::from).to_vec(),
        constants["fallbackModels"].as_array().unwrap().clone(),
    );
    let pairs = |values: Vec<(&'static str, &'static str)>| labeled(values);
    report.check(
        || "modes".into(),
        pairs(
            Mode::ALL
                .iter()
                .map(|mode| (mode.id(), mode.label()))
                .collect(),
        ),
        choices(&constants["modes"], "key"),
    );
    report.check(
        || "auth preferences".into(),
        described(
            AuthPreference::ALL
                .iter()
                .map(|item| (item.id(), item.label(), item.description())),
        ),
        choices(&constants["authPreferences"], "id"),
    );
    report.check(
        || "themes".into(),
        labeled(AVAILABLE_THEMES),
        choices(&constants["themes"], "id"),
    );
    report.check(
        || "logo styles".into(),
        described(
            StartupLogoStyle::ALL
                .iter()
                .map(|item| (item.id(), item.label(), item.description())),
        ),
        choices(&constants["startupLogoStyles"], "id"),
    );
    report.check(
        || "header lines".into(),
        pairs(
            StartupHeaderMiddleLine::ALL
                .iter()
                .map(|item| (item.id(), item.label()))
                .collect(),
        ),
        choices(&constants["startupHeaderLines"], "id"),
    );
    report.check(
        || "logo renderers".into(),
        pairs(
            StartupLogoRendering::ALL
                .iter()
                .map(|item| (item.id(), item.label()))
                .collect(),
        ),
        choices(&constants["startupLogoRenderers"], "id"),
    );
    report.check(
        || "approval policies".into(),
        pairs(
            ApprovalPolicy::ALL
                .iter()
                .map(|item| (item.id(), item.label()))
                .collect(),
        ),
        choices(&constants["approvalPolicies"], "id"),
    );
    report.check(
        || "sandbox modes".into(),
        pairs(
            SandboxMode::ALL
                .iter()
                .map(|item| (item.id(), item.label()))
                .collect(),
        ),
        choices(&constants["sandboxModes"], "id"),
    );
    report.check(
        || "network access".into(),
        pairs(
            NetworkAccess::ALL
                .iter()
                .map(|item| (item.id(), item.label()))
                .collect(),
        ),
        choices(&constants["networkAccess"], "id"),
    );
    report.check(
        || "service tiers".into(),
        pairs(
            ServiceTier::ALL
                .iter()
                .map(|item| (item.id(), item.label()))
                .collect(),
        ),
        choices(&constants["serviceTiers"], "id"),
    );
    report.check(
        || "personalities".into(),
        pairs(
            Personality::ALL
                .iter()
                .map(|item| (item.id(), item.label()))
                .collect(),
        ),
        choices(&constants["personalities"], "id"),
    );

    // Written in the reference's key order, the defaults are the same text.
    report.check(
        || "default runtime config".into(),
        ubume_json::to_string(&RuntimeConfig {
            reasoning_level: BUILT_IN_REASONING.to_string(),
            ..RuntimeConfig::default()
        })
        .unwrap(),
        ubume_json::stringify(&constants["defaultRuntimeConfig"]),
    );
    report.check(
        || "header defaults".into(),
        ubume_json::to_string(&HeaderConfig::default()).unwrap(),
        ubume_json::stringify(&constants["headerDefaults"]),
    );

    let definitions: Vec<Value> = USER_SETTING_DEFINITIONS
        .iter()
        .map(|definition| {
            ubume_json::json!({
                "key": definition.key,
                "label": definition.label,
                "description": definition.description,
                "options": definition.options.iter().map(|option| ubume_json::json!({"value": option.value, "label": option.label})).collect::<Vec<_>>(),
            })
        })
        .collect();
    report.check(
        || "user setting definitions".into(),
        &Value::Array(definitions),
        &constants["userSettings"],
    );

    for case in &golden.strings {
        let what = |name: &str| format!("{name} of {:?}", case.text);
        report.check(
            || what("mode label"),
            format_mode_label(&case.text),
            case.mode_label.clone(),
        );
        report.check(
            || what("mode command"),
            resolve_mode_command(&case.text).map(|mode| mode.id().to_string()),
            case.mode_command.clone(),
        );
        report.check(
            || what("backend label"),
            format_backend_label(&case.text),
            case.backend_label.as_str(),
        );
        // Only Ubume has a name for no level.
        let label = match case.text.as_str() {
            "" => "Default".to_string(),
            _ => case.reasoning_label.clone(),
        };
        report.check(
            || what("reasoning label"),
            format_reasoning_label(&case.text),
            label,
        );
        report.check(
            || what("auth label"),
            format_auth_preference_label(&case.text),
            case.auth_label.as_str(),
        );
        report.check(
            || what("theme label"),
            format_theme_label(&case.text),
            case.theme_label.as_str(),
        );
        report.check(
            || what("logo style label"),
            format_startup_logo_style_label(&case.text),
            case.logo_style_label.as_str(),
        );
        report.check(
            || what("busy loader"),
            parse_busy_loader_setting_value(&case.text),
            case.busy_loader,
        );
    }

    for case in &golden.values {
        let what = |name: &str| format!("{name} of {}", case.value);
        report.check(
            || what("logo style"),
            normalize_startup_logo_style(&case.value).id(),
            case.logo_style.as_str(),
        );
        report.check(
            || what("animation"),
            normalize_startup_animation(&case.value),
            case.animation,
        );
        report.check(
            || what("middle line"),
            normalize_startup_header_middle_line(&case.value).id(),
            case.middle_line.as_str(),
        );
        report.check(
            || what("rendering"),
            normalize_startup_logo_rendering(&case.value).id(),
            case.rendering.as_str(),
        );
    }

    for case in &golden.rotation {
        let mode = Mode::from_id(&case.mode).expect("a known mode");
        report.check(
            || format!("next after {}", case.mode),
            next_mode(mode).id(),
            case.next.as_str(),
        );
        let rotating = next_rotating_mode(mode, case.plan_mode);
        report.check(
            || format!("rotation from {} plan {}", case.mode, case.plan_mode),
            (rotating.mode.id(), rotating.plan_mode),
            (case.rotating.mode.as_str(), case.rotating.plan_mode),
        );
    }

    for case in &golden.tokens {
        report.check(
            || format!("tokens for {} characters", case.chars),
            estimate_tokens(case.chars),
            case.tokens,
        );
    }

    report.finish("settings");
}
