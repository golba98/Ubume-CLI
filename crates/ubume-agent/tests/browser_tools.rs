//! The `browser_*` tools against what the reference's do, recorded in
//! `golden/agent/browser_tools.json`.

use std::sync::{Arc, Mutex};

use serde::Deserialize;
use ubume_agent::event::NewEvent;
use ubume_agent::fs::Observations;
use ubume_agent::sandbox::{ApprovalOutcome, Approver, SandboxMode, SandboxPolicy};
use ubume_agent::tool::{
    EventLog, SessionContext, SpillStore, ToolCall, ToolError, ToolSet, schema,
};
use ubume_agent::tools::browser::{AskBrowser, browser_tools};
use ubume_core::computer_use::types::BrowserToolName;
use ubume_core::env::{Env, Platform};
use ubume_core::{CancelToken, Host};
use ubume_json::{Object, Value, json, stringify};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    schemas: Vec<Value>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    tool: String,
    arguments: Object,
    #[serde(default)]
    vision: bool,
    reply: Reply,
    #[serde(default)]
    aborted: bool,
    sent: Vec<Value>,
    expect: Value,
}

#[derive(Deserialize, Clone)]
struct Reply {
    result: Option<Value>,
    fails: Option<String>,
}

/// Answers with a case's reply and notes what it was asked, as the reference's request has it.
#[derive(Default)]
struct Worker {
    reply: Mutex<Option<Reply>>,
    asked: Mutex<Vec<Value>>,
}

impl AskBrowser for Worker {
    fn execute(
        &self,
        session_id: &str,
        call_id: &str,
        tool: BrowserToolName,
        arguments: &Object,
        _cancel: &CancelToken,
    ) -> Result<Value, String> {
        self.asked.lock().unwrap().push(json!({
            "method": "browser/execute",
            "params": {
                "sessionId": session_id,
                "callId": call_id,
                "tool": tool.id(),
                "arguments": arguments,
            },
        }));
        let reply = self.reply.lock().unwrap().clone().expect("a reply");
        match reply.fails {
            Some(error) => Err(error),
            None => Ok(reply.result.unwrap_or(Value::Null)),
        }
    }
}

struct Nothing;

impl Approver for Nothing {
    fn request(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &CancelToken,
    ) -> ApprovalOutcome {
        ApprovalOutcome::Unavailable
    }
}

impl EventLog for Nothing {
    fn append(&self, _: NewEvent) -> Result<u64, String> {
        Ok(0)
    }
}

impl SpillStore for Nothing {
    fn save(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
        Err("no store".into())
    }
}

fn session(vision: bool) -> SessionContext {
    SessionContext {
        id: "s1".into(),
        host: Host {
            env: Env::default(),
            platform: Platform::current(),
            cwd: "/".into(),
            home: "/".into(),
        },
        cwd: "/".into(),
        policy: SandboxPolicy {
            mode: SandboxMode::ReadOnly,
            workspace_root: "/".into(),
        },
        observations: Observations::default(),
        vision,
        approver: Arc::new(Nothing),
        log: Arc::new(Nothing),
        spill: Arc::new(Nothing),
    }
}

/// One call as the loop makes it: the arguments are checked against the schema first.
fn call(tools: &ToolSet, worker: &Worker, case: &Case) -> Value {
    *worker.reply.lock().unwrap() = Some(case.reply.clone());
    worker.asked.lock().unwrap().clear();
    let tool = tools.get(&case.tool).expect("a known tool");
    let session = session(case.vision);
    let cancel = CancelToken::new();
    if case.aborted {
        cancel.cancel();
    }
    let arguments = Value::Object(case.arguments.clone());
    let violations = schema::violations(&tool.schema().parameters, &arguments, "");
    let result = if violations.is_empty() {
        let call = ToolCall {
            id: "c1",
            session: &session,
            cancel: &cancel,
        };
        tool.execute(&case.arguments, &call)
    } else {
        Err(ToolError::invalid_arguments(&violations))
    };
    match result {
        Ok(output) => json!({
            "content": ubume_json::to_value(&output.content).unwrap(),
            "meta": output.meta,
        }),
        Err(error) => json!({
            "error": error.message,
            "info": error.info.map(|(name, code)| [name, code]),
        }),
    }
}

#[test]
fn offers_and_answers_what_the_reference_does() {
    let golden: Golden = load_golden("agent", "browser_tools.json");
    let worker = Arc::new(Worker::default());
    let tools = ToolSet::new(browser_tools(Arc::clone(&worker) as Arc<dyn AskBrowser>));
    let mut report = Report::default();
    let offered = ubume_json::to_value(&tools.schemas()).unwrap();
    report.check(
        || "what a model is offered".into(),
        stringify(&offered),
        stringify(&Value::Array(golden.schemas.clone())),
    );
    for case in &golden.cases {
        let got = call(&tools, &worker, case);
        report.check(
            || case.name.clone(),
            stringify(&got),
            stringify(&case.expect),
        );
        report.check(
            || format!("{}: what the worker is asked", case.name),
            stringify(&Value::Array(worker.asked.lock().unwrap().clone())),
            stringify(&Value::Array(case.sent.clone())),
        );
    }
    for tool in tools.schemas() {
        let found = tools.get(&tool.name).unwrap();
        assert!(!found.runs_in_parallel(&Object::new()), "{}", tool.name);
        assert!(found.timeout().is_none(), "{}", tool.name);
    }
    report.finish("browser_tools.json");
}
