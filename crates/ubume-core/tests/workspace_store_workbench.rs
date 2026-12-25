//! Replays the workbench cases recorded from the reference
//! (`parity/core/workspace_store_workbench.ts`). Each case is a saved conversation whose
//! workbench holds every key the workbench saves, less one: the store loads it and saves it
//! again, and the record it loads, the diagnostics and the bytes it writes must equal the
//! reference's. A case the reference accepts is a key its validator never checks, so a
//! snapshot without it, as an older version wrote it, must load.
//!
//! A second set of cases puts values of other types in each place in turn; for those only a
//! digest of the saved bytes is recorded.
//!
//! The first test also lists the keys the typed workbench model cannot do without even though the
//! reference never checks them: the snapshots the model refuses on its own but the store reads
//! by filling those keys in.

#![cfg(unix)]

use std::fs;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::Value;
use ubume_core::session::workbench_snapshot::{WorkbenchRejection, parse_workbench_detailed};
use ubume_core::workspace::conversation_store::{
    ConversationStore, ConversationStoreOptions, metadata_value, parse_session,
    present_metadata_keys, record_message_value,
};
use ubume_core::{Env, Host, ManualClock, Platform};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    path: Option<Vec<Value>>,
    accepted: bool,
    input: String,
    loaded_session: Option<Value>,
    saved: String,
    diagnostics: Vec<String>,
}

fn describe(path: &Option<Vec<Value>>) -> String {
    match path {
        None => "(nothing deleted)".to_string(),
        Some(steps) => steps
            .iter()
            .map(|step| match step {
                Value::String(key) => key.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join("."),
    }
}

/// Values compare as the reference's JSON: numbers by their JavaScript spelling.
fn canonical(value: &Value) -> Value {
    serde_json::from_str(&ubume_json::stringify(value)).unwrap()
}

fn recovery_names(text: &str) -> String {
    regex::Regex::new(r"snapshot\.recovery-[0-9a-f-]{36}\.json")
        .unwrap()
        .replace_all(text, "snapshot.recovery-<uuid>.json")
        .into_owned()
}

#[test]
fn workbench_snapshots_load_and_save_as_the_reference() {
    let golden: Golden = load_golden("core", "workspace_store_workbench.json");
    let mut report = Report::default();
    let root = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(root.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let workspace = format!("{base}/project");
    let conversations = format!("{base}/conversations");
    fs::create_dir_all(&workspace).unwrap();
    let platform = Platform::current();
    let mut env = Env::new(platform);
    env.set("HOME", &format!("{base}/home"));
    env.set("UBUME_DATA_DIR", &format!("{base}/data"));
    let host = Host::new(platform, env, &format!("{base}/home"), &workspace);
    let now = ubume_core::time::parse_iso("2026-02-01T00:00:00.000Z", ubume_core::time::Zone::UTC)
        .unwrap();
    let norm = |text: &str| recovery_names(&text.replace(&base, "<base>"));

    // Keys the reference never checks but the typed model cannot do without.
    let mut needs_defaults: Vec<String> = Vec::new();
    for (index, case) in golden.cases.iter().enumerate() {
        let what = || format!("case {index} without {}", describe(&case.path));
        let id = format!("chat_w{index}");
        let folder = format!("{conversations}/{id}");
        fs::create_dir_all(&folder).unwrap();
        let input = case.input.replace("<base>", &base);
        fs::write(format!("{folder}/snapshot.json"), &input).unwrap();

        let raw: Value = serde_json::from_str(&input).unwrap();
        let session = &raw["session"];
        let model_alone = parse_workbench_detailed(session);
        let ours = parse_session(session);
        report.check(
            || format!("{} accepted", what()),
            ours.is_ok(),
            case.accepted,
        );
        if case.accepted && matches!(model_alone, Err(WorkbenchRejection::Unrepresentable(_))) {
            needs_defaults.push(describe(&case.path));
        }

        let diagnostics = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&diagnostics);
        let options = ConversationStoreOptions {
            root_dir: Some(conversations.clone()),
            clock: Some(Arc::new(ManualClock::new(now))),
            id_factory: Some(Box::new(|| "unused".to_string())),
            on_diagnostic: Some(Box::new(move |message: &str| {
                sink.lock().unwrap().push(message.to_string());
            })),
            ..ConversationStoreOptions::default()
        };
        let mut store = ConversationStore::new(&host, &workspace, options);
        let Some(record) = store.load(&id) else {
            report.check(|| format!("{} loads", what()), false, true);
            continue;
        };
        let loaded = record
            .session
            .as_ref()
            .map(|session| store.written_session(&id, session).unwrap());
        report.check(
            || format!("{} loaded session", what()),
            loaded.as_ref().map(canonical),
            case.loaded_session.as_ref().map(canonical),
        );
        // The metadata and messages are the reference's too; the saved bytes cover their order.
        let _ = (
            metadata_value(&record.metadata, &present_metadata_keys(&record.metadata)),
            record.messages.iter().map(record_message_value).count(),
        );
        if let Err(error) = store.save(&record) {
            report.check(|| format!("{} saves", what()), error.message(), "");
            continue;
        }
        let saved = fs::read_to_string(format!("{folder}/snapshot.json")).unwrap();
        let saved = norm(&saved);
        report.check(|| format!("{} saved bytes", what()), &saved, &case.saved);
        let got: Vec<String> = diagnostics
            .lock()
            .unwrap()
            .iter()
            .map(|line| norm(line))
            .collect();
        report.check(
            || format!("{} diagnostics", what()),
            got,
            case.diagnostics.clone(),
        );
    }
    println!(
        "keys the reference never checks that the workbench model needs defaults for ({}):",
        needs_defaults.len()
    );
    for path in &needs_defaults {
        println!("  {path}");
    }
    report.finish("workspace_store_workbench");
}

#[derive(Deserialize)]
struct ValueGolden {
    values: Vec<Value>,
    cases: Vec<ValueCase>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValueCase {
    path: Vec<Value>,
    value: usize,
    accepted: bool,
    loaded: bool,
    loaded_record: bool,
    saved_sha256: String,
    diagnostics: Vec<String>,
}

fn replaced(session: &Value, path: &[Value], value: &Value) -> Value {
    let mut copy = session.clone();
    let mut slot = &mut copy;
    for step in path {
        slot = match step {
            Value::String(key) => &mut slot[key.as_str()],
            other => &mut slot[other.as_u64().unwrap() as usize],
        };
    }
    *slot = value.clone();
    copy
}

#[test]
fn values_of_other_types_load_and_save_as_the_reference() {
    use sha2::{Digest, Sha256};

    let deletions: Golden = load_golden("core", "workspace_store_workbench.json");
    let golden: ValueGolden = load_golden("core", "workspace_store_workbench_values.json");
    let mut report = Report::default();
    let root = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(root.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let workspace = format!("{base}/project");
    let conversations = format!("{base}/conversations");
    fs::create_dir_all(&workspace).unwrap();
    let platform = Platform::current();
    let mut env = Env::new(platform);
    env.set("HOME", &format!("{base}/home"));
    env.set("UBUME_DATA_DIR", &format!("{base}/data"));
    let host = Host::new(platform, env, &format!("{base}/home"), &workspace);
    let now = ubume_core::time::parse_iso("2026-02-01T00:00:00.000Z", ubume_core::time::Zone::UTC)
        .unwrap();
    let norm = |text: &str| recovery_names(&text.replace(&base, "<base>"));

    // The snapshot with every key, as the first deletion case holds it.
    let full_input: Value =
        serde_json::from_str(&deletions.cases[0].input.replace("<base>", &base)).unwrap();
    let mut path_indexes: Vec<String> = Vec::new();
    let mut refused_wide: Vec<String> = Vec::new();
    for case in &golden.cases {
        let described = describe(&Some(case.path.clone()));
        if !path_indexes.contains(&described) {
            path_indexes.push(described.clone());
        }
        let path_index = path_indexes.len() - 1;
        let value = &golden.values[case.value];
        let what = || format!("{described} = {value}");
        let id = format!("chat_v{path_index}-{}", case.value);
        let folder = format!("{conversations}/{id}");
        fs::create_dir_all(&folder).unwrap();
        let mut input = full_input.clone();
        input["metadata"]["id"] = Value::String(id.clone());
        input["session"] = replaced(&full_input["session"], &case.path, value);
        fs::write(
            format!("{folder}/snapshot.json"),
            format!("{}\n", ubume_json::stringify_pretty(&input)),
        )
        .unwrap();
        let accepted = parse_session(&input["session"]).is_ok();
        // A whole number past 64 bits in a key the reference checks as an integer (event and
        // turn ids, checkpoint counts) passes its check but no integer type holds it. The
        // workbench is then refused as an invalid one is: the dialogue alone is restored
        // and the snapshot is backed up before it is overwritten.
        let too_wide = case.accepted
            && !accepted
            && value
                .as_f64()
                .is_some_and(|number| number.abs() >= 9_223_372_036_854_775_808.0)
            && case
                .path
                .last()
                .and_then(Value::as_str)
                .is_some_and(|key| ["id", "turnId", "messageCount"].contains(&key));
        if too_wide {
            refused_wide.push(what());
        } else {
            report.check(|| format!("{} accepted", what()), accepted, case.accepted);
        }

        let diagnostics = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&diagnostics);
        let options = ConversationStoreOptions {
            root_dir: Some(conversations.clone()),
            clock: Some(Arc::new(ManualClock::new(now))),
            id_factory: Some(Box::new(|| "unused".to_string())),
            on_diagnostic: Some(Box::new(move |message: &str| {
                sink.lock().unwrap().push(message.to_string());
            })),
            ..ConversationStoreOptions::default()
        };
        let mut store = ConversationStore::new(&host, &workspace, options);
        let record = store.load(&id);
        report.check(
            || format!("{} loads", what()),
            record.is_some(),
            case.loaded_record,
        );
        if let Some(record) = &record {
            report.check(
                || format!("{} loads the workbench", what()),
                record.session.is_some(),
                case.loaded && !too_wide,
            );
            if let Err(error) = store.save(record) {
                report.check(|| format!("{} saves", what()), error.message(), "");
                continue;
            }
        }
        if too_wide {
            let got: Vec<String> = diagnostics
                .lock()
                .unwrap()
                .iter()
                .map(|line| norm(line))
                .collect();
            let invalid = format!(
                "Conversation {id}: auxiliary session data is invalid; restored dialogue only."
            );
            let preserved = format!(
                "Conversation {id}: original auxiliary data preserved at \
                 <base>/conversations/{id}/snapshot.recovery-<uuid>.json."
            );
            report.check(
                || format!("{} refused as invalid", what()),
                got,
                vec![invalid.clone(), invalid, preserved],
            );
            continue;
        }
        let saved = norm(&fs::read_to_string(format!("{folder}/snapshot.json")).unwrap());
        let digest: String = Sha256::digest(saved.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        report.check(
            || format!("{} saved bytes", what()),
            digest,
            case.saved_sha256.clone(),
        );
        let got: Vec<String> = diagnostics
            .lock()
            .unwrap()
            .iter()
            .map(|line| norm(line))
            .collect();
        report.check(
            || format!("{} diagnostics", what()),
            got,
            case.diagnostics.clone(),
        );
    }
    println!(
        "workbenches the reference loads but no integer type can hold ({}):",
        refused_wide.len()
    );
    for case in &refused_wide {
        println!("  {case}");
    }
    report.finish("workspace_store_workbench_values");
}
