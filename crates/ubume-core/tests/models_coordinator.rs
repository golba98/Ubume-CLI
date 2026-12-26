//! Replays the selection coordinator against the reference (`parity/core/models_coordinator.ts`):
//! seeded operation sequences, each step followed by the whole observable state.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use ubume_core::ManualClock;
use ubume_core::models::selection_coordinator::{
    LocalSelection, LocalSelectionChanges, LocalSelectionPhase, SelectionCoordinator,
    SelectionTransition,
};
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::failures::ProviderFailure;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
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

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Op {
    Begin {
        route: ProviderRoute,
        connection: String,
    },
    BeginLocal {
        backend: LocalBackendId,
        connection: String,
        config: Box<ProviderWorkspaceOverride>,
    },
    UpdateLocal {
        transition: i64,
        changes: Object,
    },
    #[serde(rename_all = "camelCase")]
    BindLocalModel {
        transition: i64,
        model_id: String,
        backend: LocalBackendId,
    },
    #[serde(rename_all = "camelCase")]
    Navigate {
        provider_id: Option<ProviderId>,
    },
    Finish {
        transition: i64,
    },
    Commit {
        transition: i64,
    },
    Reject {
        connection: String,
        model: String,
        failure: usize,
        revision: Option<u64>,
    },
    Validate {
        connection: String,
        route: ProviderRoute,
        revision: Option<u64>,
    },
    Cancel,
    Advance {
        ms: u64,
    },
    Unsubscribe,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransitionView {
    current: bool,
    owns: bool,
    aborted: bool,
    route: ProviderRoute,
    model_generation: Option<u64>,
    local: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    op: Op,
    result: Value,
    version: u64,
    heard: u64,
    navigation: u64,
    selected_provider_id: Option<ProviderId>,
    candidate: Option<usize>,
    committed_local: Value,
    last_validated_route: Option<ProviderRoute>,
    interactive_selection: bool,
    transitions: Vec<TransitionView>,
    pairs: Vec<(Value, u64, f64)>,
}

#[derive(Deserialize)]
struct Sequence {
    seed: u64,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    connections: Vec<String>,
    models: Vec<String>,
    failures: Vec<ProviderFailure>,
    sequences: Vec<Sequence>,
}

fn changes(record: &Object) -> LocalSelectionChanges {
    fn field<T: serde::de::DeserializeOwned>(record: &Object, key: &str) -> Option<Option<T>> {
        record.get(key).map(|value| match value {
            Value::Null => None,
            other => Some(serde_json::from_value(other.clone()).unwrap()),
        })
    }
    LocalSelectionChanges {
        config: field(record, "config").flatten(),
        discovery: field(record, "discovery"),
        validation: field(record, "validation"),
        checked_at: field(record, "checkedAt"),
        phase: field::<String>(record, "phase").flatten().map(|phase| {
            [
                LocalSelectionPhase::Checking,
                LocalSelectionPhase::Picking,
                LocalSelectionPhase::Failed,
                LocalSelectionPhase::Validating,
            ]
            .into_iter()
            .find(|candidate| candidate.id() == phase)
            .unwrap()
        }),
        message: field(record, "message"),
        retryable: field(record, "retryable"),
    }
}

fn local_json(local: Option<LocalSelection>) -> Value {
    let Some(local) = local else {
        return Value::Null;
    };
    let mut record = Object::new();
    record.insert("config".into(), json(&local.config));
    if let Some(discovery) = &local.discovery {
        record.insert("discovery".into(), json(discovery));
    }
    if let Some(validation) = &local.validation {
        record.insert("validation".into(), json(validation));
    }
    if let Some(checked_at) = local.checked_at {
        record.insert("checkedAt".into(), json(&checked_at));
    }
    record.insert("phase".into(), Value::String(local.phase.id().into()));
    if let Some(message) = local.message {
        record.insert("message".into(), Value::String(message));
    }
    if let Some(retryable) = local.retryable {
        record.insert("retryable".into(), Value::Bool(retryable));
    }
    Value::Object(record)
}

fn committed_json(state: &SelectionCoordinator) -> Value {
    state.committed_local.as_ref().map_or(Value::Null, |local| {
        let mut record = Object::new();
        record.insert("route".into(), json(&local.route));
        record.insert("connection".into(), Value::String(local.connection.clone()));
        record.insert("config".into(), json(&local.config));
        Value::Object(record)
    })
}

#[test]
fn operation_sequences_match_the_reference() {
    let golden: Golden = load_golden("core", "models_coordinator.json");
    let mut report = Report::default();
    for sequence in &golden.sequences {
        let clock = ManualClock::new(1_700_000_000_000.0);
        let mut state = SelectionCoordinator::new(Arc::new(clock.clone()));
        let heard = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&heard);
        let mut listener = Some(state.subscribe(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let mut transitions: Vec<SelectionTransition> = Vec::new();
        let at = |transitions: &[SelectionTransition], index: i64| {
            usize::try_from(index)
                .ok()
                .map(|index| transitions[index].clone())
        };
        for (number, step) in sequence.steps.iter().enumerate() {
            let what = || format!("seed {} step {number}", sequence.seed);
            let result = match &step.op {
                Op::Begin { route, connection } => {
                    let transition = state.begin(route.clone(), connection);
                    transitions.push(transition.clone());
                    ubume_json::json!([transition.id(), transition.navigation()])
                }
                Op::BeginLocal {
                    backend,
                    connection,
                    config,
                } => {
                    let transition = state.begin_local(*backend, connection, config);
                    transitions.push(transition.clone());
                    ubume_json::json!([transition.id(), transition.navigation()])
                }
                Op::UpdateLocal {
                    transition,
                    changes: record,
                } => {
                    if let Some(transition) = at(&transitions, *transition) {
                        state.update_local(&transition, changes(record));
                    }
                    Value::Null
                }
                Op::BindLocalModel {
                    transition,
                    model_id,
                    backend,
                } => {
                    if let Some(transition) = at(&transitions, *transition) {
                        state.bind_local_model(
                            &transition,
                            ProviderRoute {
                                provider_id: ProviderId::Local,
                                model_id: model_id.clone(),
                                backend_kind: ProviderBackendKind::LocalOpenaiCompatible,
                                reasoning: None,
                                local_backend: Some(*backend),
                            },
                        );
                    }
                    Value::Null
                }
                Op::Navigate { provider_id } => {
                    state.navigate(*provider_id);
                    Value::Null
                }
                Op::Finish { transition } => {
                    if let Some(transition) = at(&transitions, *transition) {
                        state.finish(&transition);
                    }
                    Value::Null
                }
                Op::Commit { transition } => match at(&transitions, *transition) {
                    Some(transition) => Value::Bool(state.commit(&transition)),
                    None => Value::Null,
                },
                Op::Reject {
                    connection,
                    model,
                    failure,
                    revision,
                } => {
                    state.reject(
                        connection,
                        model,
                        golden.failures[*failure].clone(),
                        *revision,
                    );
                    Value::Null
                }
                Op::Validate {
                    connection,
                    route,
                    revision,
                } => {
                    state.validate(connection, route, *revision);
                    Value::Null
                }
                Op::Cancel => {
                    state.cancel();
                    Value::Null
                }
                Op::Advance { ms } => {
                    clock.advance(Duration::from_millis(*ms));
                    Value::Null
                }
                Op::Unsubscribe => match listener.take() {
                    Some(id) => Value::Bool(state.unsubscribe(id)),
                    None => Value::Null,
                },
            };
            report.check(what, result, step.result.clone());
            report.check(what, state.snapshot(), step.version);
            report.check(what, heard.load(Ordering::SeqCst), step.heard);
            report.check(what, state.navigation_token(), step.navigation);
            report.check(what, state.selected_provider_id, step.selected_provider_id);
            report.check(
                what,
                state.candidate.as_ref().map(|candidate| {
                    transitions
                        .iter()
                        .position(|t| t.ptr_eq(candidate))
                        .unwrap()
                }),
                step.candidate,
            );
            report.check(
                what,
                committed_json(&state),
                numbers_as_doubles(&step.committed_local),
            );
            report.check(
                what,
                state.last_validated_route.clone(),
                step.last_validated_route.clone(),
            );
            report.check(
                what,
                state.interactive_selection,
                step.interactive_selection,
            );
            report.check(what, transitions.len(), step.transitions.len());
            for (index, (transition, view)) in transitions.iter().zip(&step.transitions).enumerate()
            {
                let what = || format!("seed {} step {number} transition {index}", sequence.seed);
                report.check(what, state.is_current(transition), view.current);
                report.check(what, state.owns_navigation(transition), view.owns);
                report.check(what, transition.signal().is_cancelled(), view.aborted);
                report.check(what, transition.route(), view.route.clone());
                report.check(what, transition.model_generation(), view.model_generation);
                report.check(
                    what,
                    local_json(transition.local()),
                    numbers_as_doubles(&view.local),
                );
            }
            let mut pairs = step.pairs.iter();
            for connection in &golden.connections {
                for model in &golden.models {
                    let (want_state, want_revision, want_delay) = pairs.next().unwrap();
                    let what = || {
                        format!(
                            "seed {} step {number} pair {connection:?}/{model:?}",
                            sequence.seed
                        )
                    };
                    let got_state = state.state(connection, model).map_or(Value::Null, |s| {
                        let mut record = Object::new();
                        record.insert("status".into(), Value::String(s.status.id().into()));
                        if let Some(failure) = &s.failure {
                            record.insert("failure".into(), json(failure));
                        }
                        Value::Object(record)
                    });
                    report.check(what, got_state, numbers_as_doubles(want_state));
                    report.check(what, state.revision(connection, model), *want_revision);
                    report.check(what, state.retry_delay_now(connection, model), *want_delay);
                }
            }
        }
    }
    report.finish("models_coordinator");
}

#[test]
fn listeners_may_read_the_coordinator_state_they_were_told_about() {
    // The reference calls listeners synchronously after each change; a listener here sees
    // the change through shared state the caller owns.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let clock = ManualClock::new(0.0);
    let mut state = SelectionCoordinator::new(Arc::new(clock));
    let log = Arc::clone(&seen);
    state.subscribe(move || log.lock().unwrap().push("changed"));
    let route = ProviderRoute {
        provider_id: ProviderId::Openai,
        model_id: "gpt".into(),
        backend_kind: ProviderBackendKind::CodexCliAuth,
        reasoning: None,
        local_backend: None,
    };
    let transition = state.begin(route.clone(), "c");
    assert!(
        seen.lock().unwrap().is_empty(),
        "begin alone does not notify"
    );
    assert!(state.commit(&transition));
    state.validate("c", &route, None);
    state.finish(&transition);
    assert_eq!(seen.lock().unwrap().len(), 3);
}
