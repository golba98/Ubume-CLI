//! Replays the provider model resolvers against the reference
//! (`parity/core/provider_base_models.ts`): capability profiles, family detection and
//! context metadata, each on a fresh cache and in seeded call sequences that exercise the
//! caches themselves, and the context formatters.

use serde::Deserialize;
use ubume_core::ManualClock;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::capability_profile::{
    ModelCapabilityCache, ResolveModelCapabilityProfileOptions, detect_local_model_family,
};
use ubume_core::provider_runtime::context_metadata::{
    ContextMetadataCache, ResolveModelContextLengthOptions, context_metadata_to_model_spec,
    format_context_compact, format_context_length, format_context_meter,
};
use ubume_json::Value;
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Options {
    provider_id: String,
    model_id: String,
    provider_config: Option<ProviderWorkspaceOverride>,
    raw_metadata: Option<Value>,
    connection_key: Option<String>,
}

struct Lookup {
    provider_id: ProviderId,
    model_id: String,
    provider_config: Option<ProviderWorkspaceOverride>,
    raw_metadata: Option<Value>,
    connection_key: Option<String>,
}

impl Lookup {
    fn new(options: &Options, has_raw: bool) -> Lookup {
        Lookup {
            provider_id: ProviderId::from_id(&options.provider_id).unwrap(),
            model_id: options.model_id.clone(),
            provider_config: options.provider_config.clone(),
            raw_metadata: has_raw.then(|| options.raw_metadata.clone().unwrap_or(Value::Null)),
            connection_key: options.connection_key.clone(),
        }
    }

    fn capability(&self) -> ResolveModelCapabilityProfileOptions<'_> {
        ResolveModelCapabilityProfileOptions {
            provider_id: self.provider_id,
            model_id: &self.model_id,
            provider_config: self.provider_config.as_ref(),
            raw_metadata: self.raw_metadata.as_ref(),
            connection_key: self.connection_key.as_deref(),
        }
    }

    fn context(&self) -> ResolveModelContextLengthOptions<'_> {
        ResolveModelContextLengthOptions {
            provider_id: self.provider_id,
            model_id: &self.model_id,
            provider_config: self.provider_config.as_ref(),
            raw_metadata: self.raw_metadata.as_ref(),
            connection_key: self.connection_key.as_deref(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileCall {
    #[serde(default)]
    clear: bool,
    options: Option<Options>,
    #[serde(default)]
    has_raw: bool,
    result: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FamilyCase {
    model_id: String,
    has_raw: bool,
    raw: Value,
    family: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profiles {
    profiles: Vec<ProfileCall>,
    profile_sequences: Vec<Vec<ProfileCall>>,
    families: Vec<FamilyCase>,
}

#[test]
fn capability_profiles_and_families_match_the_reference() {
    let golden: Profiles = load_golden("core", "provider_base_profiles.json");
    let mut report = Report::default();
    let replay =
        |report: &mut Report, cache: &ModelCapabilityCache, call: &ProfileCall, at: &str| {
            let options = call.options.as_ref().unwrap();
            let lookup = Lookup::new(options, call.has_raw);
            let got = json(&cache.resolve(&lookup.capability()));
            report.check(
                || {
                    format!(
                        "{at}: profile {} {:?}",
                        options.provider_id, options.model_id
                    )
                },
                got,
                numbers_as_doubles(call.result.as_ref().unwrap()),
            );
        };
    for (index, call) in golden.profiles.iter().enumerate() {
        replay(
            &mut report,
            &ModelCapabilityCache::new(),
            call,
            &format!("case {index}"),
        );
    }
    for (index, sequence) in golden.profile_sequences.iter().enumerate() {
        let cache = ModelCapabilityCache::new();
        for (step, call) in sequence.iter().enumerate() {
            if call.clear {
                cache.clear();
            } else {
                replay(
                    &mut report,
                    &cache,
                    call,
                    &format!("sequence {index} step {step}"),
                );
            }
        }
    }
    for case in &golden.families {
        let raw = case.has_raw.then_some(&case.raw);
        report.check(
            || format!("family {:?} {:?}", case.model_id, case.raw),
            detect_local_model_family(&case.model_id, raw).map(|family| family.id().to_string()),
            case.family.clone(),
        );
    }
    report.finish("provider_base_profiles");
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextCase {
    options: Options,
    has_raw: bool,
    r#async: Value,
    sync: Value,
    spec: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextCall {
    #[serde(default)]
    clear: bool,
    options: Option<Options>,
    #[serde(default)]
    has_raw: bool,
    #[serde(default)]
    sync: bool,
    result: Option<Value>,
}

#[derive(Deserialize)]
struct FormatCase {
    value: Value,
    length: String,
    compact: String,
}

#[derive(Deserialize)]
struct MeterCase {
    used: Value,
    limit: Value,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Context {
    now: f64,
    contexts: Vec<ContextCase>,
    context_sequences: Vec<Vec<ContextCall>>,
    formats: Vec<FormatCase>,
    meters: Vec<MeterCase>,
}

/// A number from a golden: JSON numbers, the names of non-finite values, or `-0`.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(name) => match name.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0" => Some(-0.0),
            _ => None,
        },
        _ => None,
    }
}

#[test]
fn context_metadata_matches_the_reference() {
    let golden: Context = load_golden("core", "provider_base_context.json");
    let clock = ManualClock::new(golden.now);
    let mut report = Report::default();
    for (index, case) in golden.contexts.iter().enumerate() {
        let lookup = Lookup::new(&case.options, case.has_raw);
        let what = |kind: &str| {
            format!(
                "case {index} {kind}: {} {:?} raw={:?} config={:?}",
                case.options.provider_id,
                case.options.model_id,
                lookup.raw_metadata,
                case.options.provider_config
            )
        };
        let resolved = ContextMetadataCache::new().resolve(&lookup.context());
        report.check(
            || what("async"),
            json(&resolved),
            numbers_as_doubles(&case.r#async),
        );
        report.check(
            || what("sync"),
            json(&ContextMetadataCache::new().resolve_cached(&lookup.context())),
            numbers_as_doubles(&case.sync),
        );
        report.check(
            || what("spec"),
            json(&context_metadata_to_model_spec(&resolved, &clock)),
            numbers_as_doubles(&case.spec),
        );
    }
    for (index, sequence) in golden.context_sequences.iter().enumerate() {
        let cache = ContextMetadataCache::new();
        for (step, call) in sequence.iter().enumerate() {
            if call.clear {
                cache.clear();
                continue;
            }
            let lookup = Lookup::new(call.options.as_ref().unwrap(), call.has_raw);
            let got = if call.sync {
                cache.resolve_cached(&lookup.context())
            } else {
                cache.resolve(&lookup.context())
            };
            report.check(
                || format!("sequence {index} step {step}"),
                json(&got),
                numbers_as_doubles(call.result.as_ref().unwrap()),
            );
        }
    }
    for case in &golden.formats {
        let value = number(&case.value);
        report.check(
            || format!("length {:?}", case.value),
            format_context_length(value),
            case.length.clone(),
        );
        if let Some(value) = value {
            report.check(
                || format!("compact {value}"),
                format_context_compact(value),
                case.compact.clone(),
            );
        }
    }
    for case in &golden.meters {
        report.check(
            || format!("meter {:?} {:?}", case.used, case.limit),
            format_context_meter(number(&case.used), number(&case.limit)),
            case.text.clone(),
        );
    }
    report.finish("provider_base_context");
}
