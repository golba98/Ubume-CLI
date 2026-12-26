//! Replays the prompt-queue traces and continuation cases dumped from the reference by
//! `parity/core/session_model_queue.ts`.

use ubume_core::session::prompt_queue::{PromptQueue, QueuedPrompt};
use ubume_core::session::session_continuation::{assess_continuation, describe_continuation};
use ubume_core::workspace::conversation_store::ConversationRecord;
use ubume_json::{Value, json};
use ubume_testkit::{Report, golden_dir};

fn golden(name: &str) -> Value {
    let path = golden_dir("core").join(name);
    let text = std::fs::read_to_string(&path).expect("the golden is readable");
    ubume_json::parse(&text).expect("the golden is JSON")
}

fn ids(queue: &PromptQueue) -> Vec<String> {
    queue.items.iter().map(|item| item.id.clone()).collect()
}

#[test]
fn queue_traces_match_the_reference() {
    let golden = golden("session_model_queue.json");
    let mut report = Report::default();
    let mut drains = 0;
    for (trace_index, trace) in golden["traces"].as_array().unwrap().iter().enumerate() {
        let mut queue = PromptQueue::new();
        for (step_index, step) in trace["steps"].as_array().unwrap().iter().enumerate() {
            let op = &step["op"];
            let id = || op["id"].as_str().unwrap();
            let mut outcome = Value::Null;
            match op["op"].as_str().unwrap() {
                "push" => {
                    let item: QueuedPrompt = serde_json::from_value(op["item"].clone()).unwrap();
                    queue.push(item);
                }
                "remove" => queue.remove(id()),
                "move" => queue.move_by(id(), op["direction"].as_i64().unwrap()),
                "restore" => {
                    let keep: Vec<&str> = op["ids"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|id| id.as_str().unwrap())
                        .collect();
                    let items: Vec<QueuedPrompt> = queue
                        .items
                        .iter()
                        .filter(|item| keep.contains(&item.id.as_str()))
                        .cloned()
                        .collect();
                    queue.restore(items);
                }
                "pause" => queue.paused = op["paused"].as_bool().unwrap(),
                "drain" => {
                    drains += 1;
                    let start = op["start"].as_str().unwrap();
                    let ready_mode = op["ready"].as_str().unwrap();
                    let mut started: Vec<String> = Vec::new();
                    let mut ready = || match ready_mode {
                        "throw" => Err("not ready".to_string()),
                        mode => Ok(mode == "pass"),
                    };
                    let result = queue.drain(
                        (ready_mode != "none").then_some(&mut ready as &mut dyn FnMut() -> _),
                        |item| {
                            started.push(item.id.clone());
                            match start {
                                "throw" => Err("start failed".to_string()),
                                mode => Ok(mode == "accept"),
                            }
                        },
                    );
                    outcome = match result {
                        Ok(result) => json!({ "result": result, "started": started }),
                        Err(error) => json!({ "error": error, "started": started }),
                    };
                    assert!(!queue.is_draining());
                }
                other => panic!("unknown operation {other}"),
            }
            let what = || format!("trace {trace_index} step {step_index}: {op}");
            report.check(what, outcome, step["outcome"].clone());
            let want: Vec<String> = serde_json::from_value(step["ids"].clone()).unwrap();
            report.check(what, ids(&queue), want);
            report.check(what, queue.paused, step["paused"].as_bool().unwrap());
        }
    }
    assert!(drains > 1000);
    report.finish("prompt queue");
}

#[test]
fn continuation_matches_the_reference() {
    let golden = golden("session_model_queue.json");
    let mut report = Report::default();
    for (index, case) in golden["records"].as_array().unwrap().iter().enumerate() {
        let record: ConversationRecord = serde_json::from_value(case["record"].clone()).unwrap();
        let available = case["available"].as_bool().unwrap();
        report.check(
            || format!("record {index}: {}", case["record"]),
            assess_continuation(&record, available).id(),
            case["mode"].as_str().unwrap(),
        );
        report.check(
            || format!("record {index} description"),
            describe_continuation(&record),
            case["description"].as_str().unwrap(),
        );
    }
    report.finish("session continuation");
}
