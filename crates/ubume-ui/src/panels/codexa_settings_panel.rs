//! The generation settings overlay of the development-only `codexa-native` provider, built
//! on [`super::settings_panel`]. It is shown instead of the regular settings form while that
//! provider is active.
//!
//! The form is derived from the saved generation settings: each field is a fixed list of
//! choices plus the current value when it is not already listed, and an absent `top_k`
//! (`null`) is shown and edited as `off`. Saving the `evaluation` or `conversation` preset
//! replaces every field with the preset's values; `custom` rebuilds and checks the
//! individual fields. When the saved settings fail validation, a plain error line is drawn
//! instead of the form (and nothing takes the focus).

use ubume_core::provider_runtime::codexa_native_config::{
    CodexaPreset, codexa_preset, validate_codexa_generation_value,
};
use ubume_json::{Number, Object, Value, js_key_order};
use ubume_layout::{Element, TextNode};
use ubume_text::js;

use super::settings_panel::{SettingChoice, SettingRow, SettingValues};

/// The form's heading.
pub const CODEXA_SETTINGS_TITLE: &str = "Codexa Native generation";

/// The line drawn instead of the form when the saved settings are invalid.
pub const CODEXA_INVALID_SETTINGS: &str = "Invalid Codexa generation settings. Correct the codexaNative configuration before opening settings.";

const PRESET_DESCRIPTION: &str = "Evaluation: greedy / 128 / penalty 1 / seed 42. Conversation: native sampling defaults. Choose custom to apply individual controls.";

const FIELD_DESCRIPTION: &str = "Individual controls apply only with preset=custom. Temperature, top-p and top-k affect sampling only. Context: 2048 tokens; no tools.";

const CHOICES: [(&str, &[&str]); 8] = [
    ("preset", &["evaluation", "conversation", "custom"]),
    ("max_new_tokens", &["64", "128", "256", "512", "1024"]),
    ("do_sample", &["false", "true"]),
    ("temperature", &["0.2", "0.5", "0.7", "1"]),
    ("top_p", &["0.8", "0.9", "0.95", "1"]),
    ("top_k", &["off", "20", "40", "100"]),
    ("repetition_penalty", &["1", "1.05", "1.1", "1.2"]),
    ("seed", &["0", "42", "1234"]),
];

/// The form for the saved settings: its rows and the values it starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexaSettingsForm {
    /// One row per generation field.
    pub settings: Vec<SettingRow>,
    /// Every field of the checked settings as text (`null` as `off`).
    pub values: SettingValues,
}

/// JavaScript's `String(value)` for a JSON value.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => js::number_to_string(number.as_f64().unwrap_or(0.0)),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                item => js_string(item),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// The form for `options` (the saved `codexaNative` record), or `None` when its generation
/// settings are invalid and the error line is drawn instead.
pub fn codexa_settings_form(options: Option<&Object>) -> Option<CodexaSettingsForm> {
    let generation = options.and_then(|options| options.get("generation"));
    let generation = validate_codexa_generation_value(generation).ok()?;
    let values: SettingValues = generation
        .iter()
        .map(|(key, value)| {
            let text = match value {
                Value::Null => "off".to_string(),
                value => js_string(value),
            };
            (key.clone(), text)
        })
        .collect();
    let settings = CHOICES
        .iter()
        .map(|(key, items)| {
            let mut choices: Vec<String> = Vec::new();
            let current = values.get(*key).cloned().unwrap_or_default();
            for value in items
                .iter()
                .map(|item| (*item).to_string())
                .chain([current])
            {
                if !choices.contains(&value) {
                    choices.push(value);
                }
            }
            SettingRow {
                key: (*key).to_string(),
                label: key.replace('_', " "),
                description: Some(
                    if *key == "preset" {
                        PRESET_DESCRIPTION
                    } else {
                        FIELD_DESCRIPTION
                    }
                    .to_string(),
                ),
                options: choices
                    .into_iter()
                    .map(|value| SettingChoice {
                        label: value.clone(),
                        value,
                    })
                    .collect(),
            }
        })
        .collect();
    Some(CodexaSettingsForm { settings, values })
}

/// JavaScript's `Number(text)` for the decimal texts the form holds, as a JSON number;
/// `None` where the result would not be finite.
fn js_number(text: &str) -> Option<Value> {
    let trimmed = js::trim(text);
    let number = if trimmed.is_empty() {
        0.0
    } else {
        trimmed.parse::<f64>().ok()?
    };
    Number::from_f64(number).map(Value::Number)
}

/// The saved record after the form is saved with `draft`: `options` with its generation
/// settings replaced. A preset replaces every field; `custom` checks the individual fields
/// and fails with the reference's message when they are invalid.
pub fn save_codexa_settings(
    options: Option<&Object>,
    draft: &SettingValues,
) -> Result<Object, String> {
    let field = |key: &str| draft.get(key).map_or("", String::as_str);
    let next = match field("preset") {
        "evaluation" => ubume_json::to_value(&codexa_preset(CodexaPreset::Evaluation))?,
        "conversation" => ubume_json::to_value(&codexa_preset(CodexaPreset::Conversation))?,
        _ => {
            let invalid = || "Invalid Codexa generation settings.".to_string();
            let number = |key: &str| js_number(field(key)).ok_or_else(invalid);
            let mut custom = Object::new();
            custom.insert("preset".into(), Value::String("custom".into()));
            custom.insert("max_new_tokens".into(), number("max_new_tokens")?);
            custom.insert(
                "do_sample".into(),
                Value::Bool(field("do_sample") == "true"),
            );
            custom.insert("temperature".into(), number("temperature")?);
            custom.insert("top_p".into(), number("top_p")?);
            let top_k = if field("top_k") == "off" {
                Value::Null
            } else {
                number("top_k")?
            };
            custom.insert("top_k".into(), top_k);
            custom.insert("repetition_penalty".into(), number("repetition_penalty")?);
            custom.insert("seed".into(), number("seed")?);
            Value::Object(validate_codexa_generation_value(Some(&Value::Object(
                custom,
            )))?)
        }
    };
    let mut saved = options.cloned().unwrap_or_default();
    saved.insert("generation".into(), next);
    js_key_order(&mut saved);
    Ok(saved)
}

/// The error line drawn when the saved settings are invalid.
pub fn invalid_view() -> Element {
    TextNode::new(CODEXA_INVALID_SETTINGS).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_json::json;

    fn object(value: Value) -> Object {
        match value {
            Value::Object(object) => object,
            _ => Object::new(),
        }
    }

    #[test]
    fn absent_settings_start_from_the_evaluation_preset() {
        let form = codexa_settings_form(None).expect("valid");
        assert_eq!(
            form.values.get("preset").map(String::as_str),
            Some("evaluation")
        );
        assert_eq!(form.values.get("top_k").map(String::as_str), Some("off"));
        assert_eq!(
            form.values.get("temperature").map(String::as_str),
            Some("0.7")
        );
        assert_eq!(form.settings.len(), 8);
        assert_eq!(form.settings[1].label, "max new tokens");
    }

    #[test]
    fn an_unlisted_current_value_is_added_to_its_choices() {
        let options = object(json!({ "generation": { "preset": "custom", "temperature": 0.3 } }));
        let form = codexa_settings_form(Some(&options)).expect("valid");
        let temperature: Vec<&str> = form.settings[3]
            .options
            .iter()
            .map(|option| option.value.as_str())
            .collect();
        assert_eq!(temperature, vec!["0.2", "0.5", "0.7", "1", "0.3"]);
    }

    #[test]
    fn invalid_or_null_settings_show_the_error_line() {
        let invalid = object(json!({ "generation": { "temperature": -1 } }));
        assert!(codexa_settings_form(Some(&invalid)).is_none());
        let null = object(json!({ "generation": null }));
        assert!(codexa_settings_form(Some(&null)).is_none());
    }

    #[test]
    fn saving_a_preset_replaces_every_field_and_keeps_other_options() {
        let options = object(
            json!({ "python": "/usr/bin/python3", "generation": { "seed": 7 }, "device": "cpu" }),
        );
        let form = codexa_settings_form(Some(&options)).expect("valid");
        let mut draft = form.values.clone();
        draft.insert("preset".into(), "conversation".into());
        let saved = save_codexa_settings(Some(&options), &draft).expect("saved");
        assert_eq!(
            ubume_json::stringify(&Value::Object(saved)),
            r#"{"python":"/usr/bin/python3","generation":{"preset":"conversation","max_new_tokens":128,"do_sample":true,"temperature":0.7,"top_p":0.9,"top_k":null,"repetition_penalty":1,"seed":42},"device":"cpu"}"#
        );
    }

    #[test]
    fn saving_custom_rebuilds_the_fields() {
        let form = codexa_settings_form(None).expect("valid");
        let mut draft = form.values.clone();
        draft.insert("preset".into(), "custom".into());
        draft.insert("top_k".into(), "40".into());
        draft.insert("do_sample".into(), "true".into());
        let saved = save_codexa_settings(None, &draft).expect("saved");
        assert_eq!(
            ubume_json::stringify(&Value::Object(saved)),
            r#"{"generation":{"preset":"custom","max_new_tokens":128,"do_sample":true,"temperature":0.7,"top_p":0.9,"top_k":40,"repetition_penalty":1,"seed":42}}"#
        );
    }
}
