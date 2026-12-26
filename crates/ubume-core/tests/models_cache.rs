//! Replays the disk model caches against the reference (`parity/core/models_cache.ts`):
//! seeded loads, saves and startup seed reads over cache files of every shape, comparing
//! each call's result and the exact text of every cache file after every step.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::models::model_cache::{
    CachedProviderModels, SeedOptions, codex_models_cache_file, load_cached_provider_models,
    load_cached_provider_models_for, load_codex_seed_models, load_seeded_codex_capabilities,
    load_seeded_open_ai_models, save_cached_provider_models,
};
use ubume_core::provider_runtime::types::ProviderId;
use ubume_core::time::Zone;
use ubume_json::{Object, Value};
use ubume_testkit::{Report, load_golden};

/// Every number as a double, so JSON integers and doubles compare by value.
fn numbers_as_doubles(value: &Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(numbers_as_doubles).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| (key.clone(), numbers_as_doubles(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn json<T: serde::Serialize>(value: &T) -> Value {
    numbers_as_doubles(&ubume_json::to_value(value).unwrap())
}

/// The fields a `ProviderModel` holds. The reference hands back cache records as read, so
/// fields this version does not know are kept there; the typed Rust model has no place for
/// them, and they are dropped from the reference's answer before comparing.
const MODEL_KEYS: [&str; 24] = [
    "mistralExecutionClass",
    "executionVerified",
    "providerId",
    "deployment",
    "verifiedAt",
    "available",
    "capabilities",
    "contextWindow",
    "reasoningControl",
    "id",
    "modelId",
    "label",
    "description",
    "defaultReasoningLevel",
    "supportedReasoningLevels",
    "source",
    "canonicalId",
    "family",
    "version",
    "isFallback",
    "discoveryKind",
    "effortSource",
    "effortVerified",
    "raw",
];

fn project_model(model: &Value) -> Value {
    let Value::Object(record) = model else {
        return model.clone();
    };
    Value::Object(
        record
            .iter()
            .filter(|(key, _)| MODEL_KEYS.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )
}

fn project_entry(entry: &Value) -> Value {
    let Value::Object(record) = entry else {
        return entry.clone();
    };
    let mut out = Object::new();
    for (key, value) in record {
        match key.as_str() {
            "discoveredAt" | "backendKind" => {
                out.insert(key.clone(), value.clone());
            }
            "models" => {
                let models = value.as_array().map_or_else(Vec::new, |models| {
                    models.iter().map(project_model).collect()
                });
                out.insert(key.clone(), Value::Array(models));
            }
            _ => {}
        }
    }
    numbers_as_doubles(&Value::Object(out))
}

fn project_capabilities(capabilities: &Value) -> Value {
    let mut value = capabilities.clone();
    if let Some(Value::Array(models)) = value.get_mut("models") {
        for model in models {
            if let Some(raw) = model.get_mut("raw") {
                *raw = project_model(raw);
            }
        }
    }
    numbers_as_doubles(&value)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Op {
    Load {
        provider: String,
        file: Option<String>,
    },
    Save {
        provider: String,
        file: Option<String>,
        entry: Value,
    },
    CodexSeed {
        file: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    SeededOpenAi {
        codex_file: Option<String>,
        provider_file: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    SeededCapabilities {
        codex_file: Option<String>,
        provider_file: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    op: Op,
    result: Value,
    files: HashMap<String, Option<String>>,
    missing_dir: bool,
}

#[derive(Deserialize)]
struct Case {
    initial: HashMap<String, Option<String>>,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

const RECORDED: [&str; 5] = ["ubume", "legacy", "custom", "codex", "codexAlt"];

struct Layout {
    /// Kept so the folder lives as long as the layout.
    _root: tempfile::TempDir,
    /// The folder's real path, so built paths match the host's own joins.
    base: String,
    host: Host,
}

impl Layout {
    fn new() -> Layout {
        let root = tempfile::tempdir().unwrap();
        let base = root
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let home = format!("{base}/home");
        let codex = format!("{base}/codex");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&codex).unwrap();
        let env = Env::from_pairs(
            Platform::current(),
            [
                ("HOME", home.as_str()),
                ("USERPROFILE", home.as_str()),
                ("CODEX_HOME", codex.as_str()),
            ],
        );
        let host = Host::new(Platform::current(), env, &home, &base);
        Layout {
            _root: root,
            base,
            host,
        }
    }

    fn path(&self, role: &str) -> String {
        let base = &self.base;
        match role {
            "ubume" => format!("{base}/home/.ubume-model-cache.json"),
            "legacy" => format!("{base}/home/.codexa-model-cache.json"),
            "custom" => format!("{base}/custom/cache.json"),
            "missingDir" => format!("{base}/missing/cache.json"),
            "directory" => format!("{base}/custom/folder.json"),
            "codex" => format!("{base}/codex/models_cache.json"),
            "codexAlt" => format!("{base}/custom/models_cache.json"),
            other => panic!("unknown file role {other}"),
        }
    }

    fn lay_out(&self, files: &HashMap<String, Option<String>>) {
        let base = Path::new(&self.base);
        let _ = fs::remove_dir_all(base.join("custom"));
        let _ = fs::remove_dir_all(base.join("missing"));
        for role in ["ubume", "legacy", "codex"] {
            let _ = fs::remove_file(self.path(role));
        }
        fs::create_dir_all(self.path("directory")).unwrap();
        for (role, text) in files {
            if let Some(text) = text {
                fs::write(self.path(role), text).unwrap();
            }
        }
    }

    fn read(&self, role: &str) -> Option<String> {
        fs::read(self.path(role))
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn decode_entry(entry: &Value) -> CachedProviderModels {
    let mut entry = entry.clone();
    let at = match entry.get("discoveredAt") {
        Some(Value::String(name)) => match name.as_str() {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            other => panic!("unexpected discoveredAt {other}"),
        },
        Some(value) => value.as_f64().unwrap(),
        None => panic!("entry without discoveredAt"),
    };
    entry["discoveredAt"] = Value::from(0);
    let mut typed: CachedProviderModels = serde_json::from_value(entry).unwrap();
    typed.discovered_at = at;
    typed
}

#[test]
fn cache_files_and_seeds_match_the_reference() {
    let golden: Golden = load_golden("core", "models_cache.json");
    let layout = Layout::new();
    let mut report = Report::default();
    for (number, case) in golden.cases.iter().enumerate() {
        layout.lay_out(&case.initial);
        let mut expected = case.initial.clone();
        for (index, step) in case.steps.iter().enumerate() {
            let what = || format!("case {number} step {index}");
            let file = |role: &Option<String>| role.as_deref().map(|role| layout.path(role));
            let options = |codex: &Option<String>, provider: &Option<String>| SeedOptions {
                codex_cache_file: file(codex),
                provider_cache_file: file(provider),
                zone: Zone::UTC,
            };
            let (got, want) = match &step.op {
                Op::Load {
                    provider,
                    file: role,
                } => {
                    let loaded = match file(role) {
                        Some(path) => load_cached_provider_models(provider, &path),
                        None => load_cached_provider_models_for(&layout.host, provider),
                    };
                    (
                        loaded.map_or(Value::Null, |entry| json(&entry)),
                        project_entry(&step.result),
                    )
                }
                Op::Save {
                    provider,
                    file: role,
                    entry,
                } => {
                    let provider = ProviderId::from_id(provider).unwrap();
                    let path = file(role);
                    save_cached_provider_models(
                        &layout.host,
                        provider,
                        &decode_entry(entry),
                        path.as_deref(),
                    );
                    (Value::Null, step.result.clone())
                }
                Op::CodexSeed { file: role } => {
                    let path = file(role).unwrap_or_else(|| codex_models_cache_file(&layout.host));
                    let seed =
                        load_codex_seed_models(&path, Zone::UTC).map_or(Value::Null, |seed| {
                            numbers_as_doubles(&ubume_json::json!({
                                "fetchedAt": seed.fetched_at,
                                "models": json(&seed.models),
                            }))
                        });
                    (seed, numbers_as_doubles(&step.result))
                }
                Op::SeededOpenAi {
                    codex_file,
                    provider_file,
                } => {
                    let seeded = load_seeded_open_ai_models(
                        &layout.host,
                        &options(codex_file, provider_file),
                    );
                    (
                        seeded.map_or(Value::Null, |entry| json(&entry)),
                        project_entry(&step.result),
                    )
                }
                Op::SeededCapabilities {
                    codex_file,
                    provider_file,
                } => {
                    let seeded = load_seeded_codex_capabilities(
                        &layout.host,
                        &options(codex_file, provider_file),
                    );
                    (
                        seeded.map_or(Value::Null, |capabilities| json(&capabilities)),
                        project_capabilities(&step.result),
                    )
                }
            };
            report.check(what, got, want);
            for (role, text) in &step.files {
                expected.insert(role.clone(), text.clone());
            }
            for role in RECORDED {
                report.check(
                    || format!("case {number} step {index} file {role}"),
                    layout.read(role),
                    expected.get(role).cloned().flatten(),
                );
            }
            report.check(
                what,
                Path::new(&layout.path("missingDir"))
                    .parent()
                    .unwrap()
                    .exists(),
                step.missing_dir,
            );
        }
    }
    report.finish("models_cache");
}
