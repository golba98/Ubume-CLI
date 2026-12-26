//! Replays the model catalog against the reference (`parity/core/models_catalog.ts`):
//! connection identities under a zero salt, and seeded refresh sequences with providers that
//! answer at once, fail, or wait for a later step.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::clock::ManualClock;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::models::model_catalog::{
    CatalogContext, CatalogRefresh, CatalogSnapshot, ModelCatalog, ModelStamp,
    catalog_context_key_salted,
};
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderId, ProviderModel, ProviderModelDiscoveryResult, ProviderRuntime,
    RefreshModelsOptions,
};
use ubume_json::{Object, Tri, Value};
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

/// JSON text with every object's keys sorted, so values compare regardless of key order.
fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(record) => {
                let mut keys: Vec<&String> = record.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|key| (key.clone(), sorted(&record[key])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    ubume_json::stringify(&sorted(&numbers_as_doubles(value)))
}

/// A context from its JSON form: `localConfig` may be absent, `null` or a record.
fn context_from(value: &Value) -> CatalogContext {
    let record = value.as_object().unwrap();
    let typed = |key: &str| {
        record.get(key).map(|value| {
            serde_json::from_value::<ProviderWorkspaceOverride>(value.clone()).unwrap()
        })
    };
    CatalogContext {
        cwd: record["cwd"].as_str().unwrap().to_string(),
        provider_config: typed("providerConfig"),
        local_config: match record.get("localConfig") {
            None => Tri::Absent,
            Some(Value::Null) => Tri::Null,
            Some(value) => Tri::Value(serde_json::from_value(value.clone()).unwrap()),
        },
        local_backend: record
            .get("localBackend")
            .map(|value| serde_json::from_value(value.clone()).unwrap()),
        signal: None,
        force_refresh: None,
    }
}

// ── Connection identities ────────────────────────────────────────────────────────────────

/// An environment record as name and value pairs.
fn pairs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(String, String)>, D::Error> {
    let record = Object::deserialize(deserializer)?;
    Ok(record
        .into_iter()
        .map(|(name, value)| (name, value.as_str().unwrap_or_default().to_string()))
        .collect())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyCase {
    #[serde(deserialize_with = "pairs")]
    env: Vec<(String, String)>,
    files: HashMap<String, String>,
    provider: ProviderId,
    context: Value,
    key: String,
    workspace: ProviderWorkspaceConfig,
    route_local_backend: Option<LocalBackendId>,
    connection_key: String,
}

#[derive(Deserialize)]
struct KeyGolden {
    home: String,
    cases: Vec<KeyCase>,
}

#[test]
fn connection_identities_match_the_reference_under_a_zero_salt() {
    let golden: KeyGolden = load_golden("core", "models_catalog_keys.json");
    let salt = [0u8; 32];
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        // The reference ran on macOS; its files came from an in-memory map.
        let host = Host::new(
            Platform::Darwin,
            Env::from_pairs(Platform::Darwin, case.env.iter().map(|(n, v)| (n, v))),
            &golden.home,
            "/parity/project",
        );
        let read = |path: &str| -> Option<Vec<u8>> {
            match case.files.get(path) {
                Some(text) if text == "directory" => None,
                Some(text) => Some(text.as_bytes().to_vec()),
                None => None,
            }
        };
        let context = context_from(&case.context);
        report.check(
            || format!("case {index} key"),
            catalog_context_key_salted(&salt, &host, case.provider, &context, &read),
            case.key.clone(),
        );
        let connection = CatalogContext {
            cwd: context.cwd.clone(),
            provider_config: case
                .workspace
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&case.provider))
                .cloned(),
            local_backend: (case.provider == ProviderId::Local).then(|| {
                ubume_core::provider_launcher::local_backend::resolve_local_backend(
                    &case.workspace,
                    case.route_local_backend,
                )
            }),
            ..CatalogContext::default()
        };
        report.check(
            || format!("case {index} connection key"),
            catalog_context_key_salted(&salt, &host, case.provider, &connection, &read),
            case.connection_key.clone(),
        );
    }
    report.finish("models_catalog keys");
}

// ── Refresh sequences ────────────────────────────────────────────────────────────────────

#[derive(Deserialize, Clone)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Behavior {
    Result {
        value: Box<ProviderModelDiscoveryResult>,
    },
    Throw,
    None,
    Deferred {
        index: usize,
    },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Op {
    #[serde(rename_all = "camelCase")]
    Refresh {
        provider: ProviderId,
        backend_kind: ProviderBackendKind,
        context: Value,
        force: bool,
        signal: Option<usize>,
        behavior: Behavior,
        discover: Box<ProviderModelDiscoveryResult>,
    },
    Resolve {
        index: i64,
        value: Box<ProviderModelDiscoveryResult>,
    },
    Reject {
        index: i64,
    },
    AbortCaller {
        index: usize,
    },
    Advance {
        ms: u64,
    },
    #[serde(rename_all = "camelCase")]
    Capture {
        provider: ProviderId,
        model_id: String,
    },
    #[serde(rename_all = "camelCase")]
    Amend {
        provider: ProviderId,
        model_id: String,
        expected: Option<usize>,
    },
    GetForContext {
        provider: ProviderId,
        context: Value,
    },
    Invalidate {
        provider: ProviderId,
    },
    CancelPending {
        provider: ProviderId,
        except: Option<Value>,
    },
    Dispose,
}

#[derive(Deserialize, PartialEq, Debug)]
struct Diagnostics {
    entries: usize,
    pending: usize,
    listeners: usize,
}

#[derive(Deserialize)]
struct Step {
    op: Op,
    answer: Value,
    settled: Vec<(usize, Value)>,
    lists: HashMap<String, Value>,
    diagnostics: Diagnostics,
    heard: Vec<String>,
}

#[derive(Deserialize)]
struct Sequence {
    seed: u64,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct SequenceGolden {
    sequences: Vec<Sequence>,
}

type Answer = Result<ProviderModelDiscoveryResult, String>;

struct Scripted {
    provider_id: ProviderId,
    backend_kind: ProviderBackendKind,
    discover: ProviderModelDiscoveryResult,
    behavior: Behavior,
    deferred: Option<Arc<Mutex<Receiver<Answer>>>>,
}

impl ProviderRuntime for Scripted {
    fn provider_id(&self) -> ProviderId {
        self.provider_id
    }
    fn label(&self) -> String {
        self.provider_id.id().to_string()
    }
    fn backend_kind(&self) -> ProviderBackendKind {
        self.backend_kind
    }
    fn route_available(&self) -> bool {
        true
    }
    fn route_status(&self) -> String {
        "test".into()
    }
    fn launch_available(&self) -> bool {
        true
    }
    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        self.discover.clone()
    }
    fn refresh_models(
        &self,
        _options: &RefreshModelsOptions,
        cancel: &CancelToken,
    ) -> Option<Answer> {
        match &self.behavior {
            Behavior::Result { value } => Some(Ok((**value).clone())),
            Behavior::Throw => Some(Err("adapter failed".into())),
            Behavior::None => None,
            Behavior::Deferred { .. } => {
                let receiver = self.deferred.clone()?;
                loop {
                    if cancel.is_cancelled() {
                        return Some(Err("aborted".into()));
                    }
                    match receiver
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_millis(2))
                    {
                        Ok(answer) => return Some(answer),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return Some(Err("gone".into())),
                    }
                }
            }
        }
    }
}

/// Numbers publications in the order they are first seen; the content comes with the first
/// sighting only, as in the golden.
#[derive(Default)]
struct Identities(Vec<CatalogSnapshot>);

impl Identities {
    fn of(&mut self, snapshot: &CatalogSnapshot) -> Value {
        if let Some(index) = self.0.iter().position(|seen| seen.same(snapshot)) {
            return Value::Array(vec![Value::from(index)]);
        }
        self.0.push(snapshot.clone());
        Value::Array(vec![Value::from(self.0.len() - 1), json(snapshot.result())])
    }
}

fn expected_identity(value: &Value) -> Value {
    numbers_as_doubles(value)
}

const PROVIDERS: [ProviderId; 4] = [
    ProviderId::Mistral,
    ProviderId::Anthropic,
    ProviderId::Local,
    ProviderId::Openai,
];

#[test]
fn refresh_sequences_match_the_reference() {
    let golden: SequenceGolden = load_golden("core", "models_catalog_sequences.json");
    let host = Host::new(
        Platform::current(),
        Env::from_pairs(
            Platform::current(),
            [("HOME", "/parity/home"), ("USERPROFILE", "/parity/home")],
        ),
        "/parity/home",
        "/parity/project",
    );
    let mut report = Report::default();
    for sequence in &golden.sequences {
        let clock = ManualClock::new(1_000.0);
        let catalog = ModelCatalog::with_timeout(Arc::new(clock.clone()), Duration::from_secs(60));
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = Arc::clone(&heard);
        let listener = catalog.subscribe(move |provider, snapshot| {
            log.lock().unwrap().push(canonical(&Value::Array(vec![
                Value::String(provider.id().into()),
                json(snapshot.result()),
            ])));
        });
        let mut deferred: Vec<Sender<Answer>> = Vec::new();
        let mut callers = [CancelToken::new(), CancelToken::new()];
        let mut refreshes: Vec<CatalogRefresh> = Vec::new();
        let mut captured: Vec<Option<ModelStamp>> = Vec::new();
        let mut identities = Identities::default();
        let mut amendments = 0;
        for (number, step) in sequence.steps.iter().enumerate() {
            let what = || format!("seed {} step {number}", sequence.seed);
            let answer = match &step.op {
                Op::Refresh {
                    provider,
                    backend_kind,
                    context,
                    force,
                    signal,
                    behavior,
                    discover,
                } => {
                    let receiver = match behavior {
                        Behavior::Deferred { index } => {
                            assert_eq!(*index, deferred.len());
                            let (sender, receiver) = channel();
                            deferred.push(sender);
                            Some(Arc::new(Mutex::new(receiver)))
                        }
                        _ => None,
                    };
                    let runtime: Arc<dyn ProviderRuntime> = Arc::new(Scripted {
                        provider_id: *provider,
                        backend_kind: *backend_kind,
                        discover: (**discover).clone(),
                        behavior: behavior.clone(),
                        deferred: receiver,
                    });
                    let mut context = context_from(context);
                    context.force_refresh = force.then_some(true);
                    context.signal = signal.map(|index| callers[index].clone());
                    let refresh = catalog.start_refresh(runtime, &host, &context);
                    let shared = refreshes
                        .iter()
                        .position(|earlier| earlier.shares_request_with(&refresh))
                        .map_or(-1, |index| index as i64);
                    refreshes.push(refresh);
                    Value::from(shared)
                }
                Op::Resolve { index, value } => {
                    if let Some(sender) = usize::try_from(*index).ok().and_then(|i| deferred.get(i))
                    {
                        let _ = sender.send(Ok((**value).clone()));
                    }
                    Value::Null
                }
                Op::Reject { index } => {
                    if let Some(sender) = usize::try_from(*index).ok().and_then(|i| deferred.get(i))
                    {
                        let _ = sender.send(Err("late failure".into()));
                    }
                    Value::Null
                }
                Op::AbortCaller { index } => {
                    callers[*index].cancel();
                    callers[*index] = CancelToken::new();
                    Value::Null
                }
                Op::Advance { ms } => {
                    clock.advance(Duration::from_millis(*ms));
                    Value::Null
                }
                Op::Capture { provider, model_id } => {
                    let stamp = catalog
                        .get(*provider)
                        .and_then(|snapshot| snapshot.find_model(model_id).map(|found| found.1));
                    captured.push(stamp);
                    stamp.map_or(Value::Null, |_| Value::from(captured.len() - 1))
                }
                Op::Amend {
                    provider,
                    model_id,
                    expected,
                } => {
                    amendments += 1;
                    let label = format!("amended-{amendments}");
                    let expected = expected.and_then(|index| captured[index]);
                    Value::Bool(catalog.amend_model(
                        *provider,
                        model_id,
                        |model: &ProviderModel| ProviderModel {
                            label: label.clone(),
                            ..model.clone()
                        },
                        expected,
                    ))
                }
                Op::GetForContext { provider, context } => catalog
                    .get_for_context(*provider, &host, &context_from(context))
                    .map_or(Value::Null, |snapshot| identities.of(&snapshot)),
                Op::Invalidate { provider } => {
                    catalog.invalidate(*provider);
                    Value::Null
                }
                Op::CancelPending { provider, except } => {
                    let except = except.as_ref().map(context_from);
                    catalog.cancel_pending(*provider, &host, except.as_ref());
                    Value::Null
                }
                Op::Dispose => {
                    catalog.dispose();
                    Value::Null
                }
            };
            report.check(
                what,
                numbers_as_doubles(&answer),
                expected_identity(&step.answer),
            );
            // Let the refreshes the reference saw settle in this step settle here too.
            let settled: Vec<(usize, CatalogSnapshot)> = step
                .settled
                .iter()
                .map(|(index, _)| {
                    let snapshot = refreshes[*index]
                        .wait_timeout(Duration::from_secs(10))
                        .unwrap_or_else(|| {
                            panic!(
                                "seed {} step {number}: refresh {index} never settled",
                                sequence.seed
                            )
                        });
                    (*index, snapshot)
                })
                .collect();
            for provider in PROVIDERS {
                let got = catalog
                    .get(provider)
                    .map_or(Value::Null, |snapshot| identities.of(&snapshot));
                report.check(
                    || {
                        format!(
                            "seed {} step {number} list {}",
                            sequence.seed,
                            provider.id()
                        )
                    },
                    numbers_as_doubles(&got),
                    expected_identity(step.lists.get(provider.id()).unwrap_or(&Value::Null)),
                );
            }
            for ((index, snapshot), (want_index, want)) in settled.iter().zip(&step.settled) {
                report.check(
                    || format!("seed {} step {number} settled {index}", sequence.seed),
                    (*index, numbers_as_doubles(&identities.of(snapshot))),
                    (*want_index, expected_identity(want)),
                );
            }
            let diagnostics = catalog.diagnostics();
            report.check(
                what,
                Diagnostics {
                    entries: diagnostics.entries,
                    pending: diagnostics.pending,
                    listeners: diagnostics.listeners,
                },
                Diagnostics {
                    entries: step.diagnostics.entries,
                    pending: step.diagnostics.pending,
                    listeners: step.diagnostics.listeners,
                },
            );
            let mut got_heard: Vec<String> = std::mem::take(&mut *heard.lock().unwrap());
            got_heard.sort();
            let mut want_heard: Vec<String> = step
                .heard
                .iter()
                .map(|text| canonical(&ubume_json::parse(text).unwrap()))
                .collect();
            want_heard.sort();
            report.check(what, got_heard, want_heard);
        }
        catalog.dispose();
        catalog.unsubscribe(listener);
    }
    report.finish("models_catalog sequences");
}
