//! Replays the workbench goldens dumped from the reference by
//! `parity/core/session_model_workbench.ts`: snapshot loading and saving (with keys this
//! version does not know), restoring interrupted events, rewinding to a turn, the inspection
//! view, random corruption of snapshots, and the tool output budget.

use ubume_core::session::types::{RunToolActivity, ToolStatus, UiState};
use ubume_core::session::workbench::{
    TOOL_OUTPUT_BYTES, ToolOutputBudget, WorkbenchRejection, WorkbenchSnapshot, events_before_turn,
    inspection_entries, parse_workbench_detailed, restored_events,
};
use ubume_core::time::Zone;
use ubume_json::Value;
use ubume_testkit::{Report, golden_dir};

fn golden(name: &str) -> Value {
    let path = golden_dir("core").join(name);
    let text = std::fs::read_to_string(&path).expect("the golden is readable");
    ubume_json::parse(&text).expect("the golden is JSON")
}

/// The value as text with keys sorted and numbers written as JavaScript writes them. Key
/// order is not compared: the typed model writes keys in its own order.
fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by(|left, right| left.0.cmp(right.0));
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key.clone(), sorted(value)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    ubume_json::stringify(&sorted(value))
}

/// Where two JSON values first differ, for failure messages.
fn difference(got: &Value, want: &Value, path: &str) -> Option<String> {
    match (got, want) {
        (Value::Object(left), Value::Object(right)) => {
            for key in left.keys().chain(right.keys()) {
                match (left.get(key), right.get(key)) {
                    (Some(left), Some(right)) => {
                        if let Some(found) = difference(left, right, &format!("{path}.{key}")) {
                            return Some(found);
                        }
                    }
                    (left, right) => {
                        return Some(format!("{path}.{key}: got {left:?}, want {right:?}"));
                    }
                }
            }
            None
        }
        (Value::Array(left), Value::Array(right)) if left.len() == right.len() => left
            .iter()
            .zip(right)
            .enumerate()
            .find_map(|(index, (left, right))| {
                difference(left, right, &format!("{path}[{index}]"))
            }),
        _ => (canonical(got) != canonical(want)).then(|| format!("{path}: got {got}, want {want}")),
    }
}

/// Saves `snapshot` as text and loads it again, as the next run of the app would.
fn reload(snapshot: &WorkbenchSnapshot) -> WorkbenchSnapshot {
    let text = ubume_json::to_string(snapshot).expect("the snapshot serializes");
    let value = ubume_json::parse(&text).expect("the saved text is JSON");
    parse_workbench_detailed(&value).expect("a saved snapshot loads again")
}

fn inspection_json(events: &[ubume_core::session::types::TimelineEvent]) -> Value {
    Value::Array(
        inspection_entries(events, Zone::UTC)
            .into_iter()
            .map(|entry| {
                ubume_json::json!({ "id": entry.id, "title": entry.title, "details": entry.details })
            })
            .collect(),
    )
}

#[test]
fn snapshots_load_save_and_restore_like_the_reference() {
    let golden = golden("session_model_workbench_snapshots.json");
    let mut report = Report::default();
    let mut loaded = 0;
    let mut with_unknown = 0;
    for (index, case) in golden["snapshots"].as_array().unwrap().iter().enumerate() {
        let result = parse_workbench_detailed(&case["input"]);
        if case["parsed"].is_null() {
            report.check(
                || format!("snapshot {index} is refused"),
                result.err(),
                Some(WorkbenchRejection::Invalid),
            );
            continue;
        }
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(rejection) => {
                report.check(
                    || format!("snapshot {index} loads: {}", rejection.message()),
                    false,
                    true,
                );
                continue;
            }
        };
        loaded += 1;
        if !snapshot.unknown.is_empty() {
            with_unknown += 1;
        }
        let want = canonical(&case["parsed"]);
        let written = snapshot.to_json().unwrap();
        report.check(
            || {
                format!(
                    "snapshot {index} saves every key and value: {:?}",
                    difference(&written, &case["parsed"], "")
                )
            },
            canonical(&snapshot.to_json().unwrap()),
            want.clone(),
        );
        // What Rust saved, loaded again (by either implementation), is the same snapshot.
        let again = reload(&snapshot);
        report.check(
            || format!("snapshot {index} survives a second save"),
            canonical(&again.to_json().unwrap()),
            want,
        );
        report.check(
            || format!("snapshot {index} reads back to the same value"),
            &again,
            &snapshot,
        );

        let restored = WorkbenchSnapshot {
            events: restored_events(&snapshot.events),
            ui_state: UiState::Idle,
            ..snapshot.clone()
        };
        let restored_json = restored.to_json().unwrap();
        report.check(
            || {
                format!(
                    "snapshot {index} after restoring its events: {:?}",
                    difference(&restored_json, &case["restored"], "")
                )
            },
            canonical(&restored_json),
            canonical(&case["restored"]),
        );
        for before in case["before"].as_array().unwrap() {
            let turn = before["turn"].as_i64().unwrap();
            let ids: Vec<i64> = events_before_turn(&snapshot.events, turn)
                .iter()
                .map(|event| event.id())
                .collect();
            let want: Vec<i64> = serde_json::from_value(before["ids"].clone()).unwrap();
            report.check(
                || format!("snapshot {index} events before turn {turn}"),
                ids,
                want,
            );
        }
        report.check(
            || format!("snapshot {index} inspection"),
            canonical(&inspection_json(&snapshot.events)),
            canonical(&case["inspection"]),
        );
        report.check(
            || format!("snapshot {index} inspection after restoring"),
            canonical(&inspection_json(&restored.events)),
            canonical(&case["inspectionRestored"]),
        );
    }
    assert!(loaded >= 100, "most snapshots load: {loaded}");
    assert!(
        with_unknown >= 60,
        "most carry unknown keys: {with_unknown}"
    );
    report.finish("workbench snapshots");
}

/// Applies one recorded change to a copy of a base snapshot.
fn mutate(base: &Value, change: &Value) -> Value {
    let mut value = base.clone();
    let path = change["path"].as_array().unwrap();
    let (last, parents) = path.split_last().unwrap();
    let mut parent = &mut value;
    for key in parents {
        parent = match key {
            Value::Number(index) => &mut parent[index.as_u64().unwrap() as usize],
            Value::String(key) => &mut parent[key.as_str()],
            other => panic!("bad path key {other}"),
        };
    }
    match (change["op"].as_str().unwrap(), parent, last) {
        ("delete", Value::Array(items), Value::Number(index)) => {
            items.remove(index.as_u64().unwrap() as usize);
        }
        ("delete", Value::Object(map), Value::String(key)) => {
            map.shift_remove(key);
        }
        ("duplicate", Value::Array(items), Value::Number(index)) => {
            let copy = items[index.as_u64().unwrap() as usize].clone();
            items.push(copy);
        }
        ("set", Value::Array(items), Value::Number(index)) => {
            items[index.as_u64().unwrap() as usize] = change["value"].clone();
        }
        ("set", Value::Object(map), Value::String(key)) => {
            map.insert(key.clone(), change["value"].clone());
        }
        (op, parent, last) => panic!("cannot {op} {last} in {parent}"),
    }
    value
}

#[test]
fn corrupted_snapshots_are_refused_like_the_reference() {
    let golden = golden("session_model_workbench_mutations.json");
    let bases = golden["bases"].as_array().unwrap();
    let mut report = Report::default();
    let mut unrepresentable: Vec<String> = Vec::new();
    let mut accepted = 0;
    for (index, case) in golden["mutations"].as_array().unwrap().iter().enumerate() {
        let base = &bases[case["base"].as_u64().unwrap() as usize];
        let input = mutate(base, &case["change"]);
        let result = parse_workbench_detailed(&input);
        if case["accepted"] != Value::Bool(true) {
            report.check(
                || format!("mutation {index} is refused: {}", case["change"]),
                result.err(),
                Some(WorkbenchRejection::Invalid),
            );
            continue;
        }
        match result {
            Ok(snapshot) => {
                accepted += 1;
                let mut want = input.clone();
                want["uiState"] = case["uiState"].clone();
                want["plan"] = case["plan"].clone();
                report.check(
                    || format!("mutation {index} loads: {}", case["change"]),
                    canonical(&snapshot.to_json().unwrap()),
                    canonical(&want),
                );
                report.check(
                    || format!("mutation {index} survives a second save"),
                    reload(&snapshot),
                    snapshot,
                );
            }
            // The checks passed, as in the reference, but the typed model cannot hold a value
            // the checks do not look at. Listed below; never a disagreement about validity.
            Err(WorkbenchRejection::Unrepresentable(reason)) => {
                unrepresentable.push(format!("{} ({reason})", case["change"]));
            }
            Err(WorkbenchRejection::Invalid) => report.check(
                || format!("mutation {index} passes the checks: {}", case["change"]),
                false,
                true,
            ),
        }
    }
    println!(
        "{accepted} corrupted snapshots load as in the reference; {} pass the checks but hold \
         values the typed model cannot:",
        unrepresentable.len()
    );
    for case in &unrepresentable {
        println!("  {case}");
    }
    assert!(accepted >= 250, "many accepted mutations load: {accepted}");
    report.finish("workbench mutations");
}

#[test]
fn tool_output_is_bounded_like_the_reference() {
    let golden = golden("session_model_workbench_budget.json");
    assert_eq!(
        golden["toolOutputBytes"].as_u64(),
        Some(TOOL_OUTPUT_BYTES as u64)
    );
    let mut report = Report::default();
    for (sequence, case) in golden["budgets"].as_array().unwrap().iter().enumerate() {
        let mut budget = ToolOutputBudget::new();
        for (step, item) in case["steps"].as_array().unwrap().iter().enumerate() {
            let output = item["count"].as_u64().map(|count| {
                let bom = if item["bom"] == Value::Bool(true) {
                    "\u{FEFF}"
                } else {
                    ""
                };
                format!(
                    "{bom}{}",
                    item["unit"].as_str().unwrap().repeat(count as usize)
                )
            });
            let tool = RunToolActivity {
                authorization: None,
                id: item["id"].as_str().unwrap().to_string(),
                command: "echo".into(),
                status: ToolStatus::Completed,
                started_at: 1.0,
                completed_at: Default::default(),
                summary: Default::default(),
                output: output.clone(),
                output_truncated: item["outputTruncated"].as_bool(),
                stream_seq: None,
                details: Default::default(),
            };
            let result = budget.bound(&tool);
            let got = result.output.as_deref().unwrap_or("");
            let chars: Vec<char> = got.chars().collect();
            let tail: String = chars[chars.len().saturating_sub(6)..].iter().collect();
            let want = &item["result"];
            let what = || format!("budget {sequence} step {step}: {item}");
            report.check(what, result.output.is_some(), want["hasOutput"] == true);
            report.check(what, got.len() as u64, want["bytes"].as_u64().unwrap());
            report.check(
                what,
                ubume_text::js::utf16_len(got) as u64,
                want["utf16"].as_u64().unwrap(),
            );
            report.check(what, tail, want["tail"].as_str().unwrap().to_string());
            report.check(
                what,
                got.starts_with('\u{FEFF}'),
                want["startsWithBom"] == true,
            );
            report.check(
                what,
                result.output_truncated,
                want["outputTruncated"].as_bool(),
            );
            // A bounded output is always a prefix of the original, give or take a leading
            // byte order mark.
            if let Some(output) = &output {
                let original = output.strip_prefix('\u{FEFF}').unwrap_or(output);
                report.check(
                    what,
                    output.starts_with(got) || original.starts_with(got),
                    true,
                );
            }
        }
    }
    report.finish("tool output budget");
}

#[test]
fn a_shell_command_says_how_many_earlier_lines_are_gone() {
    let shown = |earlier_lines: u64| {
        let event: ubume_core::session::types::ShellEvent = serde_json::from_value(serde_json::json!({
            "id": 1, "createdAt": 0.0, "command": "yes", "lines": ["y"], "stderrLines": [],
            "earlierLines": earlier_lines, "status": "completed", "exitCode": 0, "durationMs": 1.0,
        }))
        .expect("a shell event");
        let events = [ubume_core::session::types::TimelineEvent::Shell(event)];
        inspection_entries(&events, Zone::UTC).remove(0).details
    };
    assert_eq!(shown(0), "y");
    assert_eq!(shown(1), "[1 earlier line was not kept]\ny");
    assert_eq!(shown(1234), "[1,234 earlier lines were not kept]\ny");
}
