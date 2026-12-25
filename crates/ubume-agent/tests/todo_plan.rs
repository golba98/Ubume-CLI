//! `todo_write` and `exit_plan_mode`, compared with the harness's own tools.

#[path = "support/bench.rs"]
mod bench;

use bench::{Bench, calls, entries, results, say, says};
use ubume_agent::event::NewEvent;
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

/// An agent whose model calls `tool` once with each of `arguments`, a step each, and what
/// came of it.
fn calling(tool: &'static str, arguments: Vec<Value>) -> Bench {
    Bench::new(move |request, _| {
        let done = request.messages.iter().flat_map(|message| &message.content);
        let done = done.filter(|block| block.kind() == "tool-result").count();
        match arguments.get(done) {
            Some(arguments) => calls(&[(&format!("call-{done}"), tool, arguments.clone())]),
            None => says("done"),
        }
    })
}

#[test]
fn the_tools_are_offered_as_the_harness_offers_them() {
    let golden: Value = load_golden("agent", "todo_plan.json");
    let bench = Bench::new(|_, _| says("done"));
    let agent = bench.agent("s", bench.blueprint());
    let offered = agent.tools().schemas();
    for want in golden["schemas"].as_array().unwrap() {
        let name = want["name"].as_str().unwrap();
        let got = offered.iter().find(|schema| schema.name == name).unwrap();
        let got = ubume_json::stringify(&ubume_json::to_value(got).unwrap());
        assert_eq!(got, ubume_json::stringify(want));
    }
}

#[test]
fn todo_lists_are_answered_and_logged_as_the_harness_does() {
    let golden: Value = load_golden("agent", "todo_plan.json");
    let cases = golden["todos"].as_array().unwrap().clone();
    let arguments = cases
        .iter()
        .map(|case| json!({ "todos": case["todos"] }))
        .collect();
    let bench = calling("todo_write", arguments);
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "go");

    let mut report = Report::default();
    let results = results(&agent);
    assert_eq!(results.len(), cases.len());
    for ((_, text, failed), case) in results.iter().zip(&cases) {
        let what = || case["todos"].to_string();
        report.check(what, text.as_str(), case["text"].as_str().unwrap());
        report.check(what, *failed, case["error"] == json!(true));
    }
    let written = entries(&agent, "todo/write");
    let written: Vec<String> = written.iter().map(ubume_json::stringify).collect();
    let appended = cases
        .iter()
        .flat_map(|case| case["appended"].as_array().unwrap());
    let appended: Vec<String> = appended.map(|e| ubume_json::stringify(&e[1])).collect();
    report.check(|| "todo/write".to_string(), written, appended);
    report.finish("todo_write");
}

#[test]
fn exit_plan_mode_refuses_as_the_harness_does() {
    let golden: Value = load_golden("agent", "todo_plan.json");
    let mut report = Report::default();
    for active in [false, true] {
        let cases = golden["plans"].as_array().unwrap().iter();
        let cases: Vec<&Value> = cases.filter(|c| c["active"] == json!(active)).collect();
        let arguments = cases.iter().map(|case| json!({ "plan": case["plan"] }));
        let bench = calling("exit_plan_mode", arguments.collect());
        let agent = bench.agent("s", bench.blueprint());
        // Nothing in this runtime writes it: only a log from elsewhere could hold it.
        if active {
            let entry = NewEvent::new("plan/mode", json!({ "active": true }));
            agent.session().append(entry).unwrap();
        }
        say(&agent, "go");
        let results = results(&agent);
        assert_eq!(results.len(), cases.len());
        for ((_, text, failed), case) in results.iter().zip(cases) {
            let what = || format!("{active} {}", case["plan"]);
            report.check(what, text.as_str(), case["text"].as_str().unwrap());
            report.check(what, *failed, true);
        }
    }
    report.finish("exit_plan_mode");
}
