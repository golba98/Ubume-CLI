//! Opening session logs, against what the reference's persistence does with the same bytes:
//! the restored entries, the model's view, the refusal and what is left on disk.

use std::fs;
use std::path::Path;

use base64::Engine as _;
use sha2::{Digest, Sha256};
use ubume_agent::event::{Event, SurfaceOp};
use ubume_agent::session::paths::{encode_segment, project_key};
use ubume_agent::session::{JsonlStore, SessionError, SessionLog, SessionStore, StoredSession};
use ubume_core::Host;
use ubume_json::{Object, Value, json};
use ubume_testkit::{Report, golden_dir};

fn golden() -> Value {
    // Read as Ubume reads it: the recording holds characters only JavaScript can.
    let text = fs::read_to_string(golden_dir("agent").join("sessions.json")).unwrap();
    ubume_json::parse(&text).unwrap()
}

fn canonical(event: &Event) -> Value {
    let mut out = Object::new();
    out.insert("type".into(), event.kind.as_str().into());
    out.insert("seq".into(), event.seq.into());
    out.insert("time".into(), (event.time as i64).into());
    out.insert("data".into(), event.data.clone());
    if let Some(sources) = &event.source_event_seqs {
        out.insert("sourceEventSeqs".into(), sources.clone().into());
    }
    match event.surface_op {
        Some(SurfaceOp::Append) => {
            out.insert("surfaceOp".into(), "append".into());
        }
        Some(SurfaceOp::Replace { start, end }) => {
            out.insert(
                "surfaceOp".into(),
                json!({"op": "replace", "start": start, "end": end}),
            );
        }
        None => {}
    }
    if event.ignorable {
        out.insert("ignorable".into(), true.into());
    }
    Value::Object(out)
}

fn restored(stored: StoredSession) -> Value {
    let mut header = ubume_json::to_value(&stored.header).unwrap();
    ubume_json::normalize(&mut header);
    let events: Vec<Value> = stored.events.iter().map(canonical).collect();
    let log = SessionLog::new(stored.header, stored.events).unwrap();
    let surface: Vec<Value> = log
        .surface()
        .iter()
        .map(|entry| {
            json!({
                "seq": entry.seq,
                "sources": entry.source_event_seqs,
                "message": entry.message.to_value(),
            })
        })
        .collect();
    json!({"header": header, "events": events, "nodes": log.nodes(), "surface": surface})
}

fn refusal(error: SessionError, root: &str) -> Value {
    let kind = match &error {
        SessionError::NotFound(_) => "NotFound",
        SessionError::Unsupported(_) => "Unsupported",
        SessionError::Failed(_) => "Failed",
    };
    let mut message = error.to_string().replace(root, "$ROOT");
    if cfg!(windows) {
        message = message.replace("\\\\", "/").replace('\\', "/");
    }
    json!({"error": {"kind": kind, "message": message}})
}

fn frames(mut bytes: &[u8]) -> Vec<String> {
    let mut texts = Vec::new();
    while !bytes.is_empty() {
        let size = zstd::zstd_safe::find_frame_compressed_size(bytes).expect("a whole frame");
        let text = zstd::stream::decode_all(&bytes[..size]).unwrap();
        texts.push(String::from_utf8(text).unwrap());
        bytes = &bytes[size..];
    }
    texts
}

fn digest(value: &Value) -> Value {
    let hash = Sha256::digest(ubume_json::stringify(value));
    let hex: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    json!({"sha256": hex})
}

fn walk(folder: &Path, found: &mut Vec<String>, root: &Path) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(&path, found, root);
        } else {
            let relative = path.strip_prefix(root).unwrap().to_string_lossy();
            found.push(relative.replace('\\', "/"));
        }
    }
}

#[test]
fn every_log_is_opened_refused_and_repaired_as_the_reference_does_it() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().canonicalize().unwrap();
        let root = home.join("sessions");
        let files: Vec<(&String, Vec<u8>)> = case["files"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(path, data)| {
                let data = base64::engine::general_purpose::STANDARD
                    .decode(data.as_str().unwrap())
                    .unwrap();
                (path, data)
            })
            .collect();
        for (path, data) in &files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }

        let host = Host::current();
        let store = JsonlStore::new(&host, home.to_str().unwrap());
        let large = case["outcome"].get("sha256").is_some();
        let root_text = host
            .flavor()
            .resolve(&host.cwd, &[home.to_str().unwrap(), "sessions"]);
        let outcome = match store.load(case["id"].as_str().unwrap()) {
            Ok(stored) if large => digest(&restored(stored)),
            Ok(stored) => restored(stored),
            Err(error) => refusal(error, &root_text),
        };
        report.check(
            || format!("{name}: outcome"),
            outcome.clone(),
            case["outcome"].clone(),
        );

        let mut changed = Object::new();
        let mut present = Vec::new();
        walk(&root, &mut present, &root);
        present.sort();
        for path in present {
            let now = fs::read(root.join(&path)).unwrap();
            if files
                .iter()
                .any(|(name, data)| **name == path && *data == now)
            {
                continue;
            }
            let texts = Value::from(frames(&now));
            changed.insert(path, if large { digest(&texts) } else { texts });
        }
        report.check(
            || format!("{name}: what is on disk afterwards"),
            Value::Object(changed),
            case["after"].clone(),
        );

        // A second opening finds a whole log and changes nothing more.
        if case["outcome"].get("error").is_none() {
            let before: Vec<Vec<u8>> = files
                .iter()
                .map(|(path, _)| fs::read(root.join(path)).unwrap())
                .collect();
            let again = store.load(case["id"].as_str().unwrap()).unwrap();
            let again = if large {
                digest(&restored(again))
            } else {
                restored(again)
            };
            report.check(|| format!("{name}: opened again"), again, outcome);
            let after: Vec<Vec<u8>> = files
                .iter()
                .map(|(path, _)| fs::read(root.join(path)).unwrap())
                .collect();
            report.check(|| format!("{name}: left alone"), after == before, true);
        }
    }
    report.finish("sessions");
}

#[test]
fn logs_are_named_as_the_reference_names_them() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["paths"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let cwd = case["cwd"].as_str();
        let project = cwd.map_or_else(|| "_no-cwd".into(), |cwd| project_key(cwd).unwrap());
        report.check(
            || format!("{id:?} in {cwd:?}"),
            format!(
                "{project}/{}/session.jsonl.zstd",
                encode_segment(id).unwrap()
            ),
            case["at"].as_str().unwrap().to_string(),
        );
    }
    assert_eq!(encode_segment(""), None);
    assert_eq!(project_key(""), None);
    report.finish("session paths");
}
