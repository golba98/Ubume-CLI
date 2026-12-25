//! The reference's own cache tests (`providerModelCache.test.ts` and
//! `codexModelsCacheSeed.test.ts`), plus the lenient reading of mistyped fields.

use std::fs;

use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::models::codex_model_capabilities::{ModelCapabilitySource, ModelCapabilityStatus};
use ubume_core::models::model_cache::{
    CachedProviderModels, SeedOptions, load_cached_provider_models,
    load_cached_provider_models_for, load_codex_seed_models, load_seeded_codex_capabilities,
    load_seeded_open_ai_models, save_cached_provider_models,
};
use ubume_core::provider_runtime::types::{
    MistralExecutionClass, ProviderBackendKind, ProviderId, ProviderModel,
};
use ubume_core::time::{Zone, parse_iso};
use ubume_json::{Value, json};

struct Fixture {
    _root: tempfile::TempDir,
    base: String,
    host: Host,
}

impl Fixture {
    fn new() -> Fixture {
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
        Fixture {
            _root: root,
            base,
            host,
        }
    }

    fn file(&self, name: &str) -> String {
        format!("{}/{name}", self.base)
    }
}

fn sample_models() -> Vec<ProviderModel> {
    serde_json::from_value(json!([{
        "id": "gpt-5.6-sol",
        "modelId": "gpt-5.6-sol",
        "label": "GPT-5.6-Sol",
        "description": "Latest frontier agentic coding model.",
        "defaultReasoningLevel": "medium",
        "supportedReasoningLevels": [
            { "id": "low", "label": "Low", "description": null },
            { "id": "high", "label": "High", "description": null }
        ],
        "source": "discovered"
    }]))
    .unwrap()
}

fn entry(discovered_at: f64, models: Vec<ProviderModel>) -> CachedProviderModels {
    CachedProviderModels {
        discovered_at,
        backend_kind: None,
        models,
    }
}

fn seed_fixture() -> Value {
    json!({
        "fetched_at": "2026-07-12T03:23:48.012262527Z",
        "client_version": "0.144.1",
        "models": [
            {
                "slug": "gpt-5.6-sol",
                "display_name": "GPT-5.6-Sol",
                "description": "Latest frontier agentic coding model.",
                "default_reasoning_level": "medium",
                "supported_reasoning_levels": [
                    { "effort": "low", "description": "Fast responses with lighter reasoning" },
                    { "effort": "medium", "description": "Balances speed and reasoning depth for everyday tasks" },
                    { "effort": "ultra", "description": "Maximum reasoning with automatic task delegation" }
                ],
                "visibility": "list"
            },
            {
                "slug": "gpt-5.5",
                "display_name": "GPT-5.5",
                "description": null,
                "default_reasoning_level": "medium",
                "supported_reasoning_levels": [{ "effort": "low" }, { "effort": "high" }],
                "visibility": "list"
            },
            {
                "slug": "codex-auto-review",
                "display_name": "Codex Auto Review",
                "default_reasoning_level": "medium",
                "supported_reasoning_levels": [{ "effort": "low" }],
                "visibility": "hide"
            }
        ]
    })
}

fn seed_time() -> f64 {
    parse_iso("2026-07-12T03:23:48.012262527Z", Zone::UTC).unwrap()
}

// ── providerModelCache.test.ts ────────────────────────────────────────────────────────────

#[test]
fn google_caches_require_antigravity_provenance_and_preserve_the_old_gemini_inventory_on_save() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    let legacy = json!({ "discoveredAt": 1, "models": sample_models() });
    fs::write(
        &file,
        ubume_json::stringify(
            &json!({ "version": 1, "providers": { "google": legacy, "antigravity": legacy } }),
        ),
    )
    .unwrap();
    assert_eq!(load_cached_provider_models("google", &file), None);
    assert_eq!(
        load_cached_provider_models("antigravity", &file),
        Some(entry(1.0, sample_models()))
    );
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Google,
        &entry(2.0, Vec::new()),
        Some(&file),
    );
    assert_eq!(
        load_cached_provider_models("google", &file).and_then(|entry| entry.backend_kind),
        Some(ProviderBackendKind::AntigravityCliAuth)
    );
    let saved = ubume_json::parse(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["legacyGoogleCli"], legacy);
    assert_eq!(saved["providers"]["antigravity"], legacy);
}

/// `mistralVibe.ts` adds `reasoningControl` to an entry that already has its `raw` record, and
/// the catalog then adds the provider and the time.
#[test]
fn a_discovered_inventory_is_saved_with_its_keys_in_the_order_discovery_built_them() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    let written = r#"{"id":"m","modelId":"m","label":"M","description":null,"defaultReasoningLevel":null,"supportedReasoningLevels":[],"available":true,"source":"config","raw":{"b":1,"a":2},"reasoningControl":{"kind":"unsupported"},"providerId":"mistral","verifiedAt":5}"#;
    let found = entry(5.0, vec![ubume_json::from_str(written).unwrap()]);
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Mistral,
        &found.discovered(ProviderId::Mistral),
        Some(&file),
    );
    let saved = ubume_json::parse(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        ubume_json::stringify(&saved["providers"]["mistral"]["models"][0]),
        written
    );
    assert_eq!(load_cached_provider_models("mistral", &file), Some(found));
}

#[test]
fn local_discovery_never_writes_disk_seeds_or_reads_legacy_local_inventories() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    let local = entry(123.0, sample_models());
    save_cached_provider_models(&fixture.host, ProviderId::Local, &local, Some(&file));
    assert!(!std::path::Path::new(&file).exists());
    let record = json!({ "discoveredAt": 123, "models": sample_models() });
    let previous = ubume_json::stringify(&json!({
        "version": 1,
        "providers": { "local": record, "openai": record },
        "localConnections": { "obsolete-process-key": record }
    }));
    fs::write(&file, &previous).unwrap();
    assert_eq!(load_cached_provider_models("local", &file), None);
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Local,
        &entry(456.0, sample_models()),
        Some(&file),
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), previous);
    assert_eq!(load_cached_provider_models("openai", &file), Some(local));
}

#[test]
fn round_trips_a_provider_entry() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(123.0, sample_models()),
        Some(&file),
    );
    let loaded = load_cached_provider_models("openai", &file).unwrap();
    assert_eq!(loaded.discovered_at, 123.0);
    assert_eq!(loaded.models.len(), 1);
    assert_eq!(loaded.models[0].model_id, "gpt-5.6-sol");
    assert_eq!(
        loaded.models[0]
            .supported_reasoning_levels
            .as_ref()
            .map(Vec::len),
        Some(2)
    );
}

#[test]
fn providers_are_isolated_from_each_other() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(1.0, sample_models()),
        Some(&file),
    );
    let mut opus = sample_models();
    opus[0].id = "opus".into();
    opus[0].model_id = "opus".into();
    opus[0].label = "Claude Opus".into();
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Anthropic,
        &entry(2.0, opus),
        Some(&file),
    );
    assert_eq!(
        load_cached_provider_models("openai", &file).unwrap().models[0].model_id,
        "gpt-5.6-sol"
    );
    assert_eq!(
        load_cached_provider_models("anthropic", &file)
            .unwrap()
            .models[0]
            .model_id,
        "opus"
    );
    assert_eq!(load_cached_provider_models("google", &file), None);
}

#[test]
fn missing_file_loads_as_null() {
    let fixture = Fixture::new();
    assert_eq!(
        load_cached_provider_models("openai", &fixture.file("model-cache.json")),
        None
    );
}

#[test]
fn corrupt_json_loads_as_null_and_is_overwritten_by_the_next_save() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    fs::write(&file, "{ not json").unwrap();
    assert_eq!(load_cached_provider_models("openai", &file), None);
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(5.0, sample_models()),
        Some(&file),
    );
    assert_eq!(
        load_cached_provider_models("openai", &file).map(|entry| entry.discovered_at),
        Some(5.0)
    );
}

#[test]
fn unknown_cache_version_loads_as_null() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    let record = json!({
        "version": 99,
        "providers": { "openai": { "discoveredAt": 1, "models": sample_models() } }
    });
    fs::write(&file, ubume_json::stringify(&record)).unwrap();
    assert_eq!(load_cached_provider_models("openai", &file), None);
}

#[test]
fn entries_with_malformed_models_load_as_null() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    fs::write(
        &file,
        r#"{"version":1,"providers":{"openai":{"discoveredAt":1,"models":[{"bogus":true}]}}}"#,
    )
    .unwrap();
    assert_eq!(load_cached_provider_models("openai", &file), None);
}

#[test]
fn verified_empty_model_inventories_replace_withdrawn_cached_models() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(9.0, sample_models()),
        Some(&file),
    );
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(10.0, Vec::new()),
        Some(&file),
    );
    let loaded = load_cached_provider_models("openai", &file).unwrap();
    assert_eq!(loaded.discovered_at, 10.0);
    assert!(loaded.models.is_empty());
}

#[test]
fn mistral_legacy_api_only_cache_rows_cannot_re_enter_the_native_vibe_picker() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    let mut native = sample_models().remove(0);
    native.model_id = "glm-5-3".into();
    native.mistral_execution_class = Some(MistralExecutionClass::NativeVibe);
    let mut custom = sample_models().remove(0);
    custom.model_id = "codestral-2508".into();
    custom.mistral_execution_class = Some(MistralExecutionClass::CustomVibe);
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Mistral,
        &entry(1.0, vec![native, custom]),
        Some(&file),
    );
    let ids: Vec<String> = load_cached_provider_models("mistral", &file)
        .unwrap()
        .models
        .into_iter()
        .map(|model| model.model_id)
        .collect();
    assert_eq!(ids, ["glm-5-3"]);
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .contains("codestral-2508")
    );
}

#[test]
fn model_cache_migration_preserves_legacy_contents_and_writes_only_ubume() {
    let fixture = Fixture::new();
    let home = &fixture.host.home;
    let legacy = format!("{home}/.codexa-model-cache.json");
    let mut native = sample_models();
    native[0].id = "codexa-934m-end3".into();
    native[0].model_id = "codexa-934m-end3".into();
    let initial = ubume_json::stringify(&json!({
        "version": 1,
        "providers": { "codexa-native": { "discoveredAt": 1, "models": native } }
    }));
    fs::write(&legacy, &initial).unwrap();
    assert_eq!(
        load_cached_provider_models_for(&fixture.host, "codexa-native")
            .unwrap()
            .models[0]
            .model_id,
        "codexa-934m-end3"
    );
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(2.0, sample_models()),
        None,
    );
    assert_eq!(fs::read_to_string(&legacy).unwrap(), initial);
    let current =
        ubume_json::parse(&fs::read_to_string(format!("{home}/.ubume-model-cache.json")).unwrap())
            .unwrap();
    assert_eq!(
        current["providers"]["codexa-native"]["models"][0]["modelId"],
        "codexa-934m-end3"
    );
    assert_eq!(
        load_cached_provider_models_for(&fixture.host, "openai")
            .unwrap()
            .models[0]
            .model_id,
        "gpt-5.6-sol"
    );
}

// ── codexModelsCacheSeed.test.ts ──────────────────────────────────────────────────────────

#[test]
fn parses_codex_cache_into_provider_models_with_reasoning_levels() {
    let fixture = Fixture::new();
    let file = fixture.file("models_cache.json");
    fs::write(&file, ubume_json::stringify(&seed_fixture())).unwrap();
    let seed = load_codex_seed_models(&file, Zone::Local).unwrap();
    assert_eq!(seed.models.len(), 2, "hidden models are filtered out");
    let sol = &seed.models[0];
    assert_eq!(sol.model_id, "gpt-5.6-sol");
    assert_eq!(sol.label, "GPT-5.6-Sol");
    assert_eq!(sol.default_reasoning_level.as_deref(), Some("medium"));
    let levels = sol.supported_reasoning_levels.as_ref().unwrap();
    assert_eq!(
        levels
            .iter()
            .map(|level| level.id.as_str())
            .collect::<Vec<_>>(),
        ["low", "medium", "ultra"]
    );
    assert_eq!(
        levels[2].description.as_deref(),
        Some("Maximum reasoning with automatic task delegation")
    );
    assert_eq!(seed.fetched_at, seed_time());
}

#[test]
fn missing_or_malformed_cache_file_yields_null() {
    let fixture = Fixture::new();
    assert_eq!(
        load_codex_seed_models(&fixture.file("missing.json"), Zone::UTC),
        None
    );
    let bad = fixture.file("bad.json");
    fs::write(&bad, "not json").unwrap();
    assert_eq!(load_codex_seed_models(&bad, Zone::UTC), None);
    let empty = fixture.file("empty.json");
    fs::write(
        &empty,
        r#"{"fetched_at":"2026-01-01T00:00:00Z","models":[]}"#,
    )
    .unwrap();
    assert_eq!(load_codex_seed_models(&empty, Zone::UTC), None);
}

#[test]
fn prefers_the_fresher_of_codex_seed_and_persisted_discovery() {
    let fixture = Fixture::new();
    let codex_file = fixture.file("models_cache.json");
    let provider_file = fixture.file("provider-cache.json");
    fs::write(&codex_file, ubume_json::stringify(&seed_fixture())).unwrap();
    let model = |id: &str, label: &str, level: Option<&str>| -> ProviderModel {
        serde_json::from_value(json!({
            "id": id, "modelId": id, "label": label, "description": null,
            "defaultReasoningLevel": level, "supportedReasoningLevels": null,
            "source": "discovered"
        }))
        .unwrap()
    };
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(
            seed_time() + 60_000.0,
            vec![model("gpt-6", "GPT-6", Some("high"))],
        ),
        Some(&provider_file),
    );
    let options = SeedOptions {
        codex_cache_file: Some(codex_file.clone()),
        provider_cache_file: Some(provider_file.clone()),
        zone: Zone::UTC,
    };
    assert_eq!(
        load_seeded_open_ai_models(&fixture.host, &options)
            .unwrap()
            .models[0]
            .model_id,
        "gpt-6",
        "newer persisted discovery wins"
    );
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(
            seed_time() - 60_000.0,
            vec![model("gpt-old", "GPT Old", None)],
        ),
        Some(&provider_file),
    );
    assert_eq!(
        load_seeded_open_ai_models(&fixture.host, &options)
            .unwrap()
            .models[0]
            .model_id,
        "gpt-5.6-sol",
        "newer codex seed wins"
    );
}

#[test]
fn builds_ready_runtime_capabilities_from_local_caches_only() {
    let fixture = Fixture::new();
    let codex_file = fixture.file("models_cache.json");
    fs::write(&codex_file, ubume_json::stringify(&seed_fixture())).unwrap();
    let capabilities = load_seeded_codex_capabilities(
        &fixture.host,
        &SeedOptions {
            codex_cache_file: Some(codex_file),
            provider_cache_file: Some(fixture.file("provider-cache.json")),
            zone: Zone::UTC,
        },
    )
    .unwrap();
    assert_eq!(capabilities.status, ModelCapabilityStatus::Ready);
    assert_eq!(capabilities.source, ModelCapabilitySource::Runtime);
    assert_eq!(capabilities.models.len(), 2);
    assert!(capabilities.models[0].is_default);
    assert_eq!(capabilities.models[0].reasoning_level_count, Some(3));
}

#[test]
fn returns_null_capabilities_when_no_cache_exists_anywhere() {
    let fixture = Fixture::new();
    assert_eq!(
        load_seeded_codex_capabilities(
            &fixture.host,
            &SeedOptions {
                codex_cache_file: Some(fixture.file("missing.json")),
                provider_cache_file: Some(fixture.file("also-missing.json")),
                zone: Zone::UTC,
            },
        ),
        None
    );
}

#[test]
fn reads_the_codex_cache_from_codex_home_when_it_is_set() {
    let fixture = Fixture::new();
    let codex_home = fixture.file("codex");
    fs::write(
        format!("{codex_home}/models_cache.json"),
        ubume_json::stringify(&seed_fixture()),
    )
    .unwrap();
    let seeded = load_seeded_open_ai_models(&fixture.host, &SeedOptions::default()).unwrap();
    assert_eq!(seeded.models[0].model_id, "gpt-5.6-sol");
}

// ── Reading fields of the wrong type ──────────────────────────────────────────────────────

#[test]
fn a_mistyped_field_is_left_out_and_the_rest_of_the_model_is_kept() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    fs::write(
        &file,
        r#"{"version":1,"providers":{"openai":{"discoveredAt":7,"backendKind":"someday-kind","models":[
            {"id":"a","modelId":"a","label":"A","description":5,"defaultReasoningLevel":"high",
             "supportedReasoningLevels":"low","contextWindow":1.5,"source":"elsewhere","family":"gpt"}
        ]}}}"#,
    )
    .unwrap();
    let loaded = load_cached_provider_models("openai", &file).unwrap();
    assert_eq!(loaded.discovered_at, 7.0);
    assert_eq!(loaded.backend_kind, None);
    let model = &loaded.models[0];
    assert_eq!(
        (
            model.id.as_str(),
            model.model_id.as_str(),
            model.label.as_str()
        ),
        ("a", "a", "A")
    );
    assert_eq!(model.description, None);
    assert_eq!(model.default_reasoning_level.as_deref(), Some("high"));
    assert_eq!(model.supported_reasoning_levels, None);
    assert!(model.context_window.is_absent());
    assert_eq!(model.source, None);
    assert_eq!(model.family.as_deref(), Some("gpt"));
}

#[test]
fn a_save_into_a_missing_folder_writes_nothing() {
    let fixture = Fixture::new();
    let file = fixture.file("missing/model-cache.json");
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(1.0, sample_models()),
        Some(&file),
    );
    assert!(!std::path::Path::new(&fixture.file("missing")).exists());
}

// ── Where the cache file differs from the reference's ─────────────────────────────────────

#[test]
fn a_cached_model_is_written_with_its_known_fields_in_one_order() {
    let fixture = Fixture::new();
    let file = fixture.file("model-cache.json");
    // The fields are out of order, the model and its entry carry fields this version does
    // not know, and the model lacks fields the app always writes.
    fs::write(
        &file,
        r#"{"version":1,"providers":{"openai":{"later":true,"models":[
            {"someday":1,"label":"A","family":"gpt","modelId":"a","id":"a"}
        ],"discoveredAt":7}}}"#,
    )
    .unwrap();
    let loaded = load_cached_provider_models("openai", &file).unwrap();
    save_cached_provider_models(&fixture.host, ProviderId::Openai, &loaded, Some(&file));
    let saved: Value = ubume_json::parse(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        ubume_json::stringify(&saved),
        concat!(
            r#"{"version":1,"providers":{"openai":{"discoveredAt":7,"models":["#,
            r#"{"id":"a","modelId":"a","label":"A","description":null,"#,
            r#""defaultReasoningLevel":null,"supportedReasoningLevels":null,"family":"gpt"}]}}}"#,
        )
    );
}

#[test]
fn a_save_that_cannot_replace_the_cache_leaves_no_temporary_file() {
    let fixture = Fixture::new();
    // The cache path is a folder, so the finished temporary file cannot take its place.
    let file = fixture.file("model-cache.json");
    fs::create_dir(&file).unwrap();
    save_cached_provider_models(
        &fixture.host,
        ProviderId::Openai,
        &entry(1.0, sample_models()),
        Some(&file),
    );
    let left: Vec<String> = fs::read_dir(&fixture.base)
        .unwrap()
        .map(|found| found.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp"))
        .collect();
    assert_eq!(left, Vec::<String>::new());
    assert!(std::path::Path::new(&file).is_dir());
}
