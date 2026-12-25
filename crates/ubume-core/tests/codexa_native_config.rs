//! Replays `golden/core/codexa_native_config.json`: generation and option validation, path
//! resolution against model registries on disk, native and CuPy discovery, the
//! complete-history filter, presets and labels. Each case is rebuilt in its own folder,
//! written as `<ROOT>` in the golden, with the home folder written as `<HOME>`.

#![cfg(unix)]

use std::fs;
use std::path::Path;

use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::codexa_native::{
    discover_codexa_cupy_models, discover_codexa_native_models, native_complete_history,
    resolve_codexa_cupy_config,
};
use ubume_core::provider_runtime::codexa_native_config::{
    CODEXA_MODELS, CODEXA_TOKENIZER_SHA256, CodexaPreset, codexa_model_label, codexa_preset,
    default_codexa_native_model_root, resolve_codexa_native_config_value,
    validate_codexa_generation_value, validate_codexa_options_value,
};
use ubume_core::workspace::conversation_store::ConversationMessage;
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

const PACKAGE: &str = "core";
const GOLDEN: &str = "codexa_native_config.json";

/// A value as the reference writes it: numbers in JavaScript form, keys compared as a set.
fn norm(value: Value) -> Value {
    serde_json::from_str(&ubume_json::stringify(&value)).unwrap()
}

fn input(case: &Value) -> Option<Value> {
    case.get("value").cloned()
}

fn outcome<T: serde::Serialize>(result: Result<T, String>) -> Value {
    match result {
        Ok(value) => serde_json::json!({ "ok": ubume_json::to_value(&value).unwrap() }),
        Err(error) => serde_json::json!({ "error": error }),
    }
}

fn platform() -> Platform {
    Platform::current()
}

fn substitute(value: &Value, root: &str) -> Value {
    serde_json::from_str(
        &serde_json::to_string(value)
            .unwrap()
            .replace("<ROOT>", root),
    )
    .unwrap()
}

/// Machine paths out: the home folder, the case folder, and the folder holding the cases.
fn normalize(value: Value, root: &str, home: &str) -> Value {
    let cases = Path::new(root)
        .parent()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let text = ubume_json::stringify(&value)
        .replace(home, "<HOME>")
        .replace(root, "<ROOT>")
        .replace(&cases, "<CASES>");
    serde_json::from_str(&text).unwrap()
}

fn env_of(value: &Value, root: &str) -> Env {
    let pairs: Vec<(String, String)> = value
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.clone(), value.as_str().unwrap().replace("<ROOT>", root)))
        .collect();
    Env::from_pairs(platform(), pairs)
}

fn write_files(root: &Path, files: &Value) {
    for file in files.as_array().unwrap() {
        let path = root.join(file["path"].as_str().unwrap());
        if file.get("dir").is_some() {
            fs::create_dir_all(&path).unwrap();
            continue;
        }
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if let Some(bytes) = file.get("bytes") {
            let bytes: Vec<u8> = bytes
                .as_array()
                .unwrap()
                .iter()
                .map(|byte| byte.as_u64().unwrap() as u8)
                .collect();
            fs::write(&path, bytes).unwrap();
        } else {
            let text = file
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("fixture")
                .replace("<ROOT>", &root.to_string_lossy());
            fs::write(&path, text).unwrap();
        }
    }
}

struct Folders {
    _dir: tempfile::TempDir,
    home: String,
    cases: std::path::PathBuf,
}

fn folders() -> Folders {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let home = base.join("home");
    fs::create_dir_all(&home).unwrap();
    Folders {
        home: home.to_string_lossy().into_owned(),
        cases: base.join("cases"),
        _dir: dir,
    }
}

#[test]
fn generation_and_option_validation_match_the_reference() {
    let golden: Value = load_golden(PACKAGE, GOLDEN);
    let mut report = Report::default();
    for case in golden["generation"].as_array().unwrap() {
        let value = input(&case["input"]);
        let got = outcome(validate_codexa_generation_value(value.as_ref()));
        report.check(
            || format!("generation {}", case["input"]),
            norm(got),
            norm(case["result"].clone()),
        );
    }
    for case in golden["options"].as_array().unwrap() {
        let value = input(&case["input"]);
        let got = match validate_codexa_options_value(value.as_ref()) {
            Ok(()) => serde_json::json!({ "ok": null }),
            Err(error) => serde_json::json!({ "error": error }),
        };
        report.check(
            || format!("options {}", case["input"]),
            got,
            case["result"].clone(),
        );
    }
    report.finish("codexa generation and option validation");
}

#[test]
fn native_paths_registries_and_discovery_match_the_reference() {
    let golden: Value = load_golden(PACKAGE, GOLDEN);
    let folders = folders();
    let mut report = Report::default();
    for (index, case) in golden["resolve"].as_array().unwrap().iter().enumerate() {
        let root_path = folders.cases.join(format!("native-{index}"));
        fs::create_dir_all(&root_path).unwrap();
        let root = root_path.to_string_lossy().into_owned();
        write_files(&root_path, &case["files"]);
        let env = env_of(&case["env"], &root);
        let host = Host::new(platform(), env.clone(), &folders.home, &root);
        let options = input(&case["options"]).map(|value| substitute(&value, &root));
        let config = resolve_codexa_native_config_value(&host, &env, options.as_ref());
        report.check(
            || format!("config of case {index}: {case}"),
            normalize(ubume_json::to_value(&config).unwrap(), &root, &folders.home),
            case["config"].clone(),
        );
        let mut dev = env.clone();
        dev.set("UBUME_CHANNEL", "local-dev");
        let discovery = discover_codexa_native_models(&host, &config, &dev, false);
        report.check(
            || format!("discovery of case {index}"),
            normalize(
                ubume_json::to_value(&discovery).unwrap(),
                &root,
                &folders.home,
            ),
            norm(case["discovery"].clone()),
        );
        let published = discover_codexa_native_models(&host, &config, &env, false);
        report.check(
            || format!("published discovery of case {index}"),
            normalize(
                ubume_json::to_value(&published).unwrap(),
                &root,
                &folders.home,
            ),
            norm(case["published"].clone()),
        );
    }
    report.finish("codexa native paths, registries and discovery");
}

#[test]
fn cupy_paths_and_discovery_match_the_reference() {
    let golden: Value = load_golden(PACKAGE, GOLDEN);
    let folders = folders();
    let mut report = Report::default();
    for (index, case) in golden["cupy"].as_array().unwrap().iter().enumerate() {
        let root_path = folders.cases.join(format!("cupy-{index}"));
        fs::create_dir_all(&root_path).unwrap();
        let root = root_path.to_string_lossy().into_owned();
        write_files(&root_path, &case["files"]);
        let env = env_of(&case["env"], &root);
        let host = Host::new(platform(), env.clone(), &folders.home, &root);
        let config = resolve_codexa_cupy_config(&host, &env);
        let dev = Env::from_pairs(platform(), [("UBUME_CHANNEL", "local-dev")]);
        let discovery = discover_codexa_cupy_models(&host, &config, &dev, false);
        report.check(
            || format!("cupy discovery of case {index}: {case}"),
            normalize(
                ubume_json::to_value(&discovery).unwrap(),
                &root,
                &folders.home,
            ),
            norm(case["discovery"].clone()),
        );
        let published = discover_codexa_cupy_models(&host, &config, &Env::new(platform()), false);
        report.check(
            || format!("cupy published discovery of case {index}"),
            normalize(
                ubume_json::to_value(&published).unwrap(),
                &root,
                &folders.home,
            ),
            norm(case["published"].clone()),
        );
    }
    report.finish("codexa cupy discovery");
}

#[test]
fn presets_labels_history_and_defaults_match_the_reference() {
    let golden: Value = load_golden(PACKAGE, GOLDEN);
    let mut report = Report::default();
    for case in golden["presets"].as_array().unwrap() {
        let preset = CodexaPreset::from_id(case["preset"].as_str().unwrap()).unwrap();
        report.check(
            || format!("preset {}", case["preset"]),
            norm(ubume_json::to_value(&codexa_preset(preset)).unwrap()),
            norm(case["generation"].clone()),
        );
    }
    for case in golden["labels"].as_array().unwrap() {
        report.check(
            || format!("label {}", case["id"]),
            codexa_model_label(case["id"].as_str().unwrap()),
            case["label"].as_str().unwrap().to_string(),
        );
    }
    for case in golden["history"].as_array().unwrap() {
        let messages: Vec<ConversationMessage> =
            serde_json::from_value(case["messages"].clone()).unwrap();
        report.check(
            || format!("history {}", case["messages"]),
            ubume_json::to_value(&native_complete_history(&messages)).unwrap(),
            case["result"].clone(),
        );
    }
    let defaults = &golden["defaults"];
    let host = Host::new(platform(), Env::new(platform()), "/home/me", "/work");
    report.check(
        || "default model root".to_string(),
        default_codexa_native_model_root(&host).replace("/home/me", "<HOME>"),
        defaults["modelRoot"].as_str().unwrap().to_string(),
    );
    report.check(
        || "tokenizer identity".to_string(),
        CODEXA_TOKENIZER_SHA256,
        defaults["tokenizerSha256"].as_str().unwrap(),
    );
    let models: Vec<Value> = CODEXA_MODELS
        .iter()
        .map(|model| serde_json::json!({ "id": model.id, "label": model.label, "sha256": model.sha256 }))
        .collect();
    report.check(
        || "models".to_string(),
        Value::Array(models),
        defaults["models"].clone(),
    );
    report.finish("codexa presets, labels, history and defaults");
}
