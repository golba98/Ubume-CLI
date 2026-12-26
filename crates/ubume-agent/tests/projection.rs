//! The bridge's view of events and arguments, against what the reference's bridge gives.

use ubume_agent::server::projection::{is_essential, policy_arguments, project};
use ubume_json::Value;
use ubume_testkit::{Report, golden_dir};

/// An event as Ubume understands it: the arguments of a call are JSON inside the JSON, and
/// half a character in them is dropped when they are read (`DIVERGENCES.md`, entry 4).
fn as_read(event: &Value) -> String {
    let mut event = event.clone();
    if let Some(Value::String(arguments)) = event.pointer_mut("/data/arguments") {
        *arguments = ubume_json::stringify(&ubume_json::parse(arguments).unwrap());
    }
    ubume_json::stringify(&event)
}

#[test]
fn events_and_arguments_are_shown_as_the_reference_shows_them() {
    // Read as Ubume reads what a child sends: the reference cuts some characters in half.
    let text = std::fs::read_to_string(golden_dir("agent").join("projection.json")).unwrap();
    let golden = ubume_json::parse(&text).unwrap();
    let list = |key: &str| golden[key].as_array().unwrap().clone();
    let mut report = Report::default();
    for (index, case) in list("events").iter().enumerate() {
        let input = &case["input"];
        let kind = input["type"].as_str().unwrap();
        let shown = project(kind, input["seq"].as_u64().unwrap(), &input["data"]);
        report.check(
            || format!("event {index} {kind}"),
            as_read(&shown.unwrap_or(Value::Null)),
            as_read(&case["out"]),
        );
    }
    for (index, case) in list("policies").iter().enumerate() {
        let tool = case["tool"].as_str().unwrap();
        report.check(
            || format!("arguments {index} of {tool}"),
            ubume_json::stringify(&policy_arguments(&case["args"], tool)),
            ubume_json::stringify(&case["out"]),
        );
    }
    for case in list("compact") {
        let vision = case["vision"].as_bool().unwrap();
        let names = case["names"].as_array().unwrap().iter();
        let kept: Vec<Value> = names
            .filter(|name| is_essential(name.as_str().unwrap(), vision))
            .cloned()
            .collect();
        report.check(
            || format!("tools for a small window, vision {vision}"),
            Value::Array(kept),
            case["out"].clone(),
        );
    }
    report.finish("projection");
}
