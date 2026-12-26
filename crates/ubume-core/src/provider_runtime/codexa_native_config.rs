//! Where the development-only Codexa Native models live and how they generate text.
//!
//! This describes configuration only; the runtime owns the loaded worker.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use ubume_json::Tri;

use crate::clock::Millis;

crate::string_enum! {
    /// A named set of decoding settings.
    pub enum CodexaPreset {
        Evaluation = "evaluation",
        Conversation = "conversation",
        Custom = "custom",
    }
}

/// The decoding settings for one generation. The field names are the ones the Python worker
/// reads, so they are written as they are spelled here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodexaGeneration {
    pub preset: CodexaPreset,
    pub max_new_tokens: u64,
    pub do_sample: bool,
    pub temperature: f64,
    pub top_p: f64,
    /// How many of the likeliest tokens to sample from; `None` for no limit.
    pub top_k: Option<u64>,
    pub repetition_penalty: f64,
    pub seed: u64,
}

/// Decoding settings in which every field is optional; an absent field keeps the preset's
/// value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PartialCodexaGeneration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<CodexaPreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_new_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub do_sample: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub top_k: Tri<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repetition_penalty: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
}

crate::string_enum! {
    /// The hardware a model runs on.
    pub enum CodexaDevice {
        Cuda = "cuda",
        Cpu = "cpu",
    }
}

/// The Codexa Native settings saved with a workspace. Every field is optional; an absent
/// field falls back to the environment and then to the built-in value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexaNativeOptions {
    /// The folder holding the model project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_root: Option<String>,
    /// The Python interpreter that runs the worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python: Option<String>,
    /// The file listing the available checkpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<CodexaDevice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// How long the worker may take to start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_timeout_ms: Option<Millis>,
    /// How long one generation may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_timeout_ms: Option<Millis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<PartialCodexaGeneration>,
}

/// The Codexa Native paths and device with every fallback settled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexaNativeConfig {
    pub model_root: String,
    pub python: String,
    /// The script that connects the app to the Python worker.
    pub bridge_script: String,
    pub registry: String,
    pub tokenizer: String,
    pub device: CodexaDevice,
    /// The checkpoint file of each model, by model id.
    pub checkpoints: IndexMap<String, String>,
    /// Why the configuration cannot be used, when it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration_error: Option<String>,
}

// ─── Behaviour ───────────────────────────────────────────────────────────────────────────

use std::path::PathBuf;

use ubume_json::{Object, Value};

use super::codexa_native::js_json::{self, JsValue};
use crate::env::Env;
use crate::host::Host;
use crate::process::process_validation::{
    ExecutableValidationOptions, RealFiles, validate_executable_for_spawn,
};

/// The SHA-256 of the one tokenizer every Codexa checkpoint was trained with.
pub const CODEXA_TOKENIZER_SHA256: &str =
    "a710b68c646d4b375331f65ee164aed4456813cc1c1b7dcc7fa2bafc9450854e";

/// One development checkpoint the app knows by identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodexaModel {
    /// The id saved in settings and sent to the worker.
    pub id: &'static str,
    /// The name shown in pickers.
    pub label: &'static str,
    /// The SHA-256 the checkpoint file must have.
    pub sha256: &'static str,
}

/// Every Codexa checkpoint, in picker order.
pub const CODEXA_MODELS: [CodexaModel; 6] = [
    CodexaModel {
        id: "codexa-934m-base",
        label: "Codexa 934M — Base",
        sha256: "808afec9923e3f00d91bcbef47643265ae5dbe6c5aeb4bd112c4e97be3d0a3a7",
    },
    CodexaModel {
        id: "codexa-934m-repair",
        label: "Codexa 934M — Repair",
        sha256: "c55f4edd1477a8ffefd03ce63d033a291eb261f6047b129baa47e10756899a4f",
    },
    CodexaModel {
        id: "codexa-934m-balanced",
        label: "Codexa 934M — Balanced",
        sha256: "a4c8c172152dd8e3ef23a7dde05bc4a4355ff548f84fc904d8d5534dd2183892",
    },
    CodexaModel {
        id: "codexa-934m-original-2h",
        label: "Codexa 934M — Original 2H",
        sha256: "374f3f1746b0ff0b24febc5176f3d20f5bb4ccadc3fb6aa24a120d1f31481918",
    },
    CodexaModel {
        id: "codexa-934m-end3",
        label: "Codexa 934M — END3",
        sha256: "4f4e5d1540eb6813ad6d6f91f1a1a503bf8952632d51f9dc6410343a8e0c456b",
    },
    CodexaModel {
        id: "codexa-934m-foundation-5h",
        label: "Codexa 934M — Foundation (step 1792)",
        sha256: "ca779a1640fa8f664356faf6db0897c9e9669b90a2e3ed35a7a23fc13144236e",
    },
];

/// The checkpoint with this id, if the app knows one.
pub fn codexa_model(id: &str) -> Option<&'static CodexaModel> {
    CODEXA_MODELS.iter().find(|model| model.id == id)
}

/// Where the model project lives when neither the settings nor the environment say: a fixed
/// folder under the home directory.
pub fn default_codexa_native_model_root(host: &Host) -> String {
    host.join(&[
        &host.home,
        "Development",
        "3-Python",
        "37-LLM From Scratch (PyTorch Codexa v1)",
        "LLM-From-Scratch",
    ])
}

/// The established decoding settings of a preset: greedy for evaluation, sampled for
/// conversation. `Custom` starts from the evaluation values.
pub fn codexa_preset(preset: CodexaPreset) -> CodexaGeneration {
    CodexaGeneration {
        preset,
        max_new_tokens: 128,
        do_sample: preset == CodexaPreset::Conversation,
        temperature: 0.7,
        top_p: 0.9,
        top_k: None,
        repetition_penalty: 1.0,
        seed: 42,
    }
}

const INVALID_GENERATION: &str = "Invalid Codexa generation settings.";

/// The preset's values as the reference's object literal holds them.
fn preset_object(conversation: bool) -> IndexMap<String, JsValue> {
    IndexMap::from([
        (
            "preset".to_string(),
            JsValue::String(
                if conversation {
                    "conversation"
                } else {
                    "evaluation"
                }
                .into(),
            ),
        ),
        ("max_new_tokens".to_string(), JsValue::Number(128.0)),
        ("do_sample".to_string(), JsValue::Bool(conversation)),
        ("temperature".to_string(), JsValue::Number(0.7)),
        ("top_p".to_string(), JsValue::Number(0.9)),
        ("top_k".to_string(), JsValue::Null),
        ("repetition_penalty".to_string(), JsValue::Number(1.0)),
        ("seed".to_string(), JsValue::Number(42.0)),
    ])
}

/// The own enumerable properties `{ ...value }` copies, in order.
fn spread_entries(value: &JsValue) -> Vec<(String, JsValue)> {
    match value {
        JsValue::Object(map) => map
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        JsValue::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| (index.to_string(), item.clone()))
            .collect(),
        JsValue::String(text) => text
            .encode_utf16()
            .enumerate()
            .map(|(index, unit)| {
                (
                    index.to_string(),
                    JsValue::String(String::from_utf16_lossy(&[unit])),
                )
            })
            .collect(),
        JsValue::Null | JsValue::Bool(_) | JsValue::Number(_) => Vec::new(),
    }
}

fn finite(value: Option<&JsValue>) -> Option<f64> {
    value
        .and_then(JsValue::as_number)
        .filter(|number| number.is_finite())
}

fn integer(value: Option<&JsValue>) -> Option<f64> {
    js_json::is_integer(value).then(|| value.and_then(JsValue::as_number).unwrap_or(0.0))
}

/// The reference's generation check over any JavaScript value; `None` is `undefined`. On
/// success the merged settings, extra keys included, in JavaScript's key order.
fn validate_generation_js(value: Option<&JsValue>) -> Result<IndexMap<String, JsValue>, String> {
    let value = match value {
        None => &JsValue::Object(IndexMap::new()),
        Some(JsValue::Null) => {
            return Err("null is not an object (evaluating 'value.preset')".to_string());
        }
        Some(value) => value,
    };
    let conversation = js_json::is_str(value.get("preset"), "conversation");
    let mut config = preset_object(conversation);
    for (key, item) in spread_entries(value) {
        config.insert(key, item);
    }
    js_json::order_keys(&mut config);
    let valid = (|| {
        let preset = config.get("preset");
        if !["evaluation", "conversation", "custom"]
            .iter()
            .any(|name| js_json::is_str(preset, name))
        {
            return None;
        }
        if !matches!(config.get("do_sample"), Some(JsValue::Bool(_))) {
            return None;
        }
        let max_new_tokens = integer(config.get("max_new_tokens"))?;
        if !(1.0..2048.0).contains(&max_new_tokens) {
            return None;
        }
        let seed = integer(config.get("seed"))?;
        if !(0.0..=2_147_483_647.0).contains(&seed) {
            return None;
        }
        if finite(config.get("temperature"))? <= 0.0 {
            return None;
        }
        let top_p = finite(config.get("top_p"))?;
        if top_p <= 0.0 || top_p > 1.0 {
            return None;
        }
        if finite(config.get("repetition_penalty"))? <= 0.0 {
            return None;
        }
        match config.get("top_k") {
            Some(JsValue::Null) => {}
            top_k => {
                let top_k = integer(top_k)?;
                if !(1.0..=16384.0).contains(&top_k) {
                    return None;
                }
            }
        }
        Some(())
    })();
    match valid {
        Some(()) => Ok(config),
        None => Err(INVALID_GENERATION.to_string()),
    }
}

/// The reference's `validateCodexaGeneration` over a value read from a settings file, which
/// may hold anything; `None` stands for an absent value. Returns the merged settings with any
/// extra keys kept, as the reference's object spread keeps them, or the error it throws.
pub fn validate_codexa_generation_value(value: Option<&Value>) -> Result<Object, String> {
    let value = value.map(JsValue::from_json);
    validate_generation_js(value.as_ref()).map(|config| js_json::to_object(&config))
}

fn as_u64(value: Option<&JsValue>) -> u64 {
    value.and_then(JsValue::as_number).unwrap_or(0.0) as u64
}

fn generation_from_js(config: &IndexMap<String, JsValue>) -> CodexaGeneration {
    let number = |key: &str| config.get(key).and_then(JsValue::as_number).unwrap_or(0.0);
    CodexaGeneration {
        preset: config
            .get("preset")
            .and_then(JsValue::as_str)
            .and_then(CodexaPreset::from_id)
            .unwrap_or(CodexaPreset::Evaluation),
        max_new_tokens: as_u64(config.get("max_new_tokens")),
        do_sample: matches!(config.get("do_sample"), Some(JsValue::Bool(true))),
        temperature: number("temperature"),
        top_p: number("top_p"),
        top_k: match config.get("top_k") {
            Some(JsValue::Number(top_k)) => Some(*top_k as u64),
            _ => None,
        },
        repetition_penalty: number("repetition_penalty"),
        seed: as_u64(config.get("seed")),
    }
}

/// Fills in the preset's defaults and checks every setting; the error is the message the
/// reference throws for an unsupported or out-of-range value.
pub fn validate_codexa_generation(
    value: &PartialCodexaGeneration,
) -> Result<CodexaGeneration, String> {
    let value = ubume_json::to_value(value).map_err(|error| error.to_string())?;
    let value = JsValue::from_json(&value);
    validate_generation_js(Some(&value)).map(|config| generation_from_js(&config))
}

const OPTION_FIELDS: [&str; 4] = ["modelRoot", "python", "registry", "systemPrompt"];

fn validate_options_js(options: Option<&JsValue>) -> Result<(), String> {
    let options = match options {
        None => return Ok(()),
        Some(JsValue::Null) => {
            return Err("null is not an object (evaluating 'options[field]')".to_string());
        }
        Some(options) => options,
    };
    for field in OPTION_FIELDS {
        if let Some(value) = options.get(field) {
            let valid = value
                .as_str()
                .is_some_and(|text| !ubume_text::js::trim(text).is_empty() && !text.contains('\0'));
            if !valid {
                return Err(format!("Invalid Codexa {field}."));
            }
        }
    }
    if let Some(device) = options.get("device")
        && !js_json::is_str(Some(device), "cuda")
        && !js_json::is_str(Some(device), "cpu")
    {
        return Err("Codexa device must be cuda or explicit cpu.".to_string());
    }
    for field in ["startupTimeoutMs", "generationTimeoutMs"] {
        if let Some(value) = options.get(field) {
            let valid = integer(Some(value)).is_some_and(|ms| (1000.0..=180_000.0).contains(&ms));
            if !valid {
                return Err("Codexa timeout must be 1000–180000 ms.".to_string());
            }
        }
    }
    if let Some(generation) = options.get("generation") {
        validate_generation_js(Some(generation))?;
    }
    Ok(())
}

/// The reference's `validateCodexaOptions` over a value read from a settings file, which may
/// hold anything; `None` stands for absent options, which are valid.
pub fn validate_codexa_options_value(options: Option<&Value>) -> Result<(), String> {
    let options = options.map(JsValue::from_json);
    validate_options_js(options.as_ref())
}

fn options_js(options: &CodexaNativeOptions) -> JsValue {
    ubume_json::to_value(options)
        .map(|value| JsValue::from_json(&value))
        .unwrap_or(JsValue::Object(IndexMap::new()))
}

/// Checks the model and path settings before a worker is resolved or loaded; the error is
/// the message the reference throws.
pub fn validate_codexa_options(options: &CodexaNativeOptions) -> Result<(), String> {
    validate_options_js(Some(&options_js(options)))
}

/// Where the file system finds `path`: relative paths are taken from the host's working
/// directory, as the reference's process resolves them.
pub(crate) fn fs_path(host: &Host, path: &str) -> PathBuf {
    if host.flavor().is_absolute(path) {
        PathBuf::from(path)
    } else {
        PathBuf::from(&host.cwd).join(path)
    }
}

/// `existsSync(path)`.
pub(crate) fn exists(host: &Host, path: &str) -> bool {
    !path.is_empty() && !path.contains('\0') && fs_path(host, path).exists()
}

/// `readFileSync(path, "utf8")`, with Node's wording when it fails.
fn read_text(host: &Host, path: &str) -> Result<String, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(fs_path(host, path))
        .map_err(|error| crate::node_error::path_error_message(&error, "open", path))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(
            |error| match crate::node_error::code_and_description(&error) {
                Some((code, description)) => format!("{code}: {description}, read"),
                None => error.to_string(),
            },
        )?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn trimmed_text(value: Option<&JsValue>) -> Option<String> {
    value
        .and_then(JsValue::as_str)
        .map(|text| ubume_text::js::trim(text).to_string())
        .filter(|text| !text.is_empty())
}

fn resolve_js(host: &Host, env: &Env, options: Option<&JsValue>) -> CodexaNativeConfig {
    let empty = JsValue::Object(IndexMap::new());
    let (option_error, options) = match validate_options_js(options) {
        Ok(()) => (None, options.unwrap_or(&empty)),
        Err(error) => (Some(error), &empty),
    };
    let flavor = host.flavor();
    let model_root = trimmed_text(options.get("modelRoot"))
        .or_else(|| {
            env.get_trimmed("CODEXA_NATIVE_MODEL_ROOT")
                .map(str::to_string)
        })
        .unwrap_or_else(|| default_codexa_native_model_root(host));
    let registry = trimmed_text(options.get("registry"))
        .or_else(|| {
            env.get_trimmed("CODEXA_NATIVE_REGISTRY")
                .map(str::to_string)
        })
        .unwrap_or_else(|| flavor.join(&[&model_root, "artifacts.codexa-native.local.json"]));
    let python = trimmed_text(options.get("python"))
        .or_else(|| env.get_trimmed("CODEXA_NATIVE_PYTHON").map(str::to_string))
        .unwrap_or_else(|| flavor.join(&[&model_root, ".venv", "bin", "python"]));
    let env_device = env.get("CODEXA_NATIVE_DEVICE");
    let device = match options.get("device").and_then(JsValue::as_str) {
        Some("cpu") => CodexaDevice::Cpu,
        Some(_) => CodexaDevice::Cuda,
        None if env_device == Some("cpu") => CodexaDevice::Cpu,
        None => CodexaDevice::Cuda,
    };
    let mut config = CodexaNativeConfig {
        bridge_script: flavor.join(&[&model_root, "scripts", "native_chat_bridge.py"]),
        model_root,
        python,
        registry,
        tokenizer: String::new(),
        device,
        checkpoints: IndexMap::new(),
        configuration_error: None,
    };
    if let Err(error) = load_registry(host, env_device, option_error, &mut config) {
        config.configuration_error = Some(error);
    }
    config
}

fn load_registry(
    host: &Host,
    env_device: Option<&str>,
    option_error: Option<String>,
    config: &mut CodexaNativeConfig,
) -> Result<(), String> {
    if let Some(error) = option_error {
        return Err(error);
    }
    validate_executable_for_spawn(
        &config.python,
        &ExecutableValidationOptions {
            label: "Codexa Python executable",
            ..ExecutableValidationOptions::default()
        },
        host,
        &RealFiles,
    )?;
    if let Some(device) = env_device
        && !device.is_empty()
        && device != "cuda"
        && device != "cpu"
    {
        return Err("Set CODEXA_NATIVE_DEVICE to cuda or explicit cpu.".to_string());
    }
    if !exists(host, &config.registry) {
        return Err("Codexa model registry is missing. Run the documented local setup.".into());
    }
    let data = js_json::parse(&read_text(host, &config.registry)?)?;
    if data == JsValue::Null {
        return Err("null is not an object (evaluating 'data.format')".to_string());
    }
    let tokenizer = match data.get("tokenizer") {
        Some(JsValue::String(tokenizer))
            if js_json::is_str(data.get("format"), "codexa-native-registry-v1")
                && js_json::is_str(data.get("tokenizer_sha256"), CODEXA_TOKENIZER_SHA256) =>
        {
            tokenizer
        }
        _ => return Err("Invalid Codexa model registry or tokenizer identity.".to_string()),
    };
    let flavor = host.flavor();
    // Registry paths must stay inside the model root: a registry can name any file.
    let resolved_root = flavor.resolve(&host.cwd, &[&config.model_root]);
    let inside_model_root = |candidate: &str, label: &str| -> Result<String, String> {
        let target = flavor.resolve(&host.cwd, &[&resolved_root, candidate]);
        let relative = flavor.relative(&host.cwd, &resolved_root, &target);
        if relative.is_empty()
            || relative == ".."
            || relative.starts_with("../")
            || relative.starts_with("..\\")
            || flavor.is_absolute(&relative)
        {
            return Err(format!("Codexa {label} path escapes modelRoot."));
        }
        Ok(target)
    };
    config.tokenizer = inside_model_root(tokenizer, "tokenizer")?;
    for model in &CODEXA_MODELS {
        let item = match data.get("models") {
            None | Some(JsValue::Null) => None,
            Some(models) => models.get(model.id),
        };
        if !js_json::truthy(item) {
            continue;
        }
        let path = item
            .and_then(|item| item.get("path"))
            .and_then(JsValue::as_str);
        let sha_matches = js_json::is_str(item.and_then(|item| item.get("sha256")), model.sha256);
        let Some(path) = path.filter(|_| sha_matches) else {
            return Err(format!("Registry identity mismatch for {}.", model.id));
        };
        config.checkpoints.insert(
            model.id.to_string(),
            inside_model_root(path, &format!("{} checkpoint", model.id))?,
        );
    }
    Ok(())
}

/// Settles the model paths from the saved options, then the environment, then the built-in
/// locations, and reads the model registry. Nothing is thrown: invalid options or registry
/// data are reported in `configuration_error`.
pub fn resolve_codexa_native_config(
    host: &Host,
    env: &Env,
    options: Option<&CodexaNativeOptions>,
) -> CodexaNativeConfig {
    let options = options.map(options_js);
    resolve_js(host, env, options.as_ref())
}

/// [`resolve_codexa_native_config`] over options read from a settings file, which may hold
/// anything; `None` stands for absent options.
pub fn resolve_codexa_native_config_value(
    host: &Host,
    env: &Env,
    options: Option<&Value>,
) -> CodexaNativeConfig {
    let options = options.map(JsValue::from_json);
    resolve_js(host, env, options.as_ref())
}

/// The name shown for a checkpoint id; the id itself when the app does not know it.
pub fn codexa_model_label(id: &str) -> String {
    codexa_model(id).map_or_else(|| id.to_string(), |model| model.label.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_defaults_and_validation_are_effective() {
        assert!(!codexa_preset(CodexaPreset::Evaluation).do_sample);
        assert!(codexa_preset(CodexaPreset::Conversation).do_sample);
        for bad in [
            r#"{"max_new_tokens":2048}"#,
            r#"{"seed":-1}"#,
            r#"{"temperature":"NaN"}"#,
            r#"{"top_p":2}"#,
            r#"{"top_k":20000}"#,
        ] {
            let value = ubume_json::parse(bad).unwrap();
            assert_eq!(
                validate_codexa_generation_value(Some(&value)).unwrap_err(),
                INVALID_GENERATION,
                "{bad}"
            );
        }
        let typed = PartialCodexaGeneration {
            preset: Some(CodexaPreset::Conversation),
            top_k: Tri::Value(40),
            ..PartialCodexaGeneration::default()
        };
        let resolved = validate_codexa_generation(&typed).unwrap();
        assert_eq!(resolved.top_k, Some(40));
        assert!(resolved.do_sample);
        let too_long = PartialCodexaGeneration {
            max_new_tokens: Some(2048),
            ..PartialCodexaGeneration::default()
        };
        assert_eq!(
            validate_codexa_generation(&too_long).unwrap_err(),
            INVALID_GENERATION
        );
    }

    #[test]
    fn model_labels_fall_back_to_the_id() {
        assert_eq!(codexa_model_label("codexa-934m-end3"), "Codexa 934M — END3");
        assert_eq!(codexa_model_label("other"), "other");
    }
}
