//! The line to Ubume, as the agents use it: what they do is told, what they want to do is
//! asked. Reference: `ubume-local-harness-bridge.js` (`wireHarnessEvents`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};

use ubume_core::CancelToken;
use ubume_core::computer_use::types::BrowserToolName;
use ubume_core::provider_runtime::local_harness::runtime::transport::{
    HarnessTransport, RequestOptions, request_blocking,
};
use ubume_json::{Object, Value, json};

use super::projection::{call_failed, policy_arguments, project};
use crate::agent::{Decision, Front};
use crate::event::{Event, SurfaceOp};
use crate::runtime::child::StopReason;
use crate::sandbox::{ApprovalOutcome, Approver};
use crate::tools::browser::AskBrowser;

/// Sends Ubume the messages of the sessions it opened. Agents these started count as theirs;
/// whatever belongs to no open session is not told, and refused when it asks.
pub struct Link {
    transport: Arc<dyn HarnessTransport>,
    /// The session of Ubume's that each session belongs to.
    owners: Mutex<HashMap<String, String>>,
    /// Whether Ubume asked for what tool rows show, and so draws every result it is told.
    tool_details: AtomicBool,
}

impl Link {
    pub fn new(transport: Arc<dyn HarnessTransport>) -> Link {
        Link {
            transport,
            owners: Mutex::default(),
            tool_details: AtomicBool::new(false),
        }
    }

    pub fn set_tool_details(&self, wanted: bool) {
        self.tool_details.store(wanted, Ordering::Relaxed);
    }

    fn owners(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.owners.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From now on the session `id` is open for Ubume.
    pub fn open(&self, id: &str) {
        self.owners().insert(id.to_string(), id.to_string());
    }

    /// Forgets the session `id` and everything that belongs to it.
    pub fn close(&self, id: &str) {
        self.owners().retain(|_, owner| owner != id);
    }

    /// The session of Ubume's that `id` belongs to.
    pub fn owner(&self, id: &str) -> Option<String> {
        self.owners().get(id).cloned()
    }

    /// The subagent's session to name beside `owner`'s, under which its calls are sent: call
    /// ids are only unique within one session. Only an Ubume that asks for details is told.
    fn subagent<'a>(&self, session: &'a str, owner: &str) -> Option<&'a str> {
        let wanted = self.tool_details.load(Ordering::Relaxed) && session != owner;
        wanted.then_some(session)
    }

    pub fn tell(&self, method: &str, params: Value) {
        self.transport.notify(method, params);
    }

    fn ask(
        &self,
        method: &str,
        fields: Vec<(&str, Value)>,
        cancel: &CancelToken,
    ) -> Result<Value, String> {
        let fields = fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value));
        let params = Value::Object(fields.collect::<Object>());
        let options = RequestOptions {
            cancel: Some(cancel.clone()),
            timeout: None,
        };
        request_blocking(self.transport.as_ref(), method, params, options)
            .map_err(|error| error.message)
    }
}

impl Front for Link {
    fn event(&self, session: &str, event: &Event) {
        // What only an Ubume that asks for details gets differs from the reference's stream.
        let result = event.kind == "tool/result" && self.tool_details.load(Ordering::Relaxed);
        // A result shortened for the model is not a new one, and its row has the whole. The
        // reference sends it all the same.
        if result && matches!(event.surface_op, Some(SurfaceOp::Replace { .. })) {
            return;
        }
        let Some(mut projected) = project(&event.kind, event.seq, &event.data) else {
            return;
        };
        // The reference tells of a failure only where it has a code. A refused call and most
        // wrong arguments have none, and their rows looked as if the call had worked.
        if result && call_failed(&event.data) {
            projected["data"]["error"] = json!({ "message": "Tool failed" });
        }
        if let Some(owner) = self.owner(session) {
            let mut params = json!({ "sessionId": owner, "event": projected });
            if let Some(child) = self.subagent(session, &owner) {
                params["childSessionId"] = child.into();
            }
            self.tell("session.event", params);
        }
    }

    fn status(&self, session: &str, running: bool) {
        if self.owner(session).as_deref() == Some(session) {
            let status = if running { "running" } else { "idle" };
            let params = json!({ "sessionId": session, "status": status });
            self.tell("session.status", params);
        }
    }

    fn child_started(&self, parent: &str, child: &str) {
        let Some(owner) = self.owner(parent) else {
            return;
        };
        self.owners().insert(child.to_string(), owner.clone());
        let params = json!({ "parentSessionId": owner, "childSessionId": child });
        self.tell("subagent.started", params);
    }

    fn child_finished(&self, parent: &str, child: &str, stop: StopReason) {
        let owner = self.owners().remove(child);
        let Some(owner) = owner.or_else(|| self.owner(parent)) else {
            return;
        };
        let completed = stop == StopReason::Completed;
        let params = json!({
            "parentSessionId": owner,
            "childSessionId": child,
            "status": if completed { "ok" } else { "error" },
            "stopReason": stop.id(),
        });
        self.tell("subagent.finished", params);
    }

    fn decide(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        arguments: &Value,
        cancel: &CancelToken,
    ) -> Result<Decision, String> {
        let deny = |reason: &str| Ok(Decision::Deny(reason.to_string()));
        let Some(owner) = self.owner(session) else {
            return deny("Unrecognized Local Harness agent session.");
        };
        let child = self.subagent(session, &owner);
        let mut question = vec![
            ("sessionId", owner.into()),
            ("callId", call.into()),
            ("tool", tool.into()),
            ("arguments", policy_arguments(arguments, tool)),
        ];
        question.extend(child.map(|child| ("childSessionId", child.into())));
        let answer = self.ask("tool/policy", question, cancel)?;
        if !answer.is_object() && !answer.is_array() {
            return deny("Ubume returned an invalid tool-policy decision.");
        }
        let reason = answer["reason"].as_str();
        match answer["kind"].as_str() {
            Some("allow") => Ok(Decision::Allow),
            Some("ask") => Ok(Decision::Ask(reason.map(str::to_string))),
            _ => deny(reason.unwrap_or("Ubume denied this tool call.")),
        }
    }
}

impl Approver for Link {
    fn request(
        &self,
        session_id: &str,
        tool: &str,
        call_id: &str,
        reason: Option<&str>,
        cancel: &CancelToken,
    ) -> ApprovalOutcome {
        let Some(owner) = self.owner(session_id) else {
            return ApprovalOutcome::Rejected;
        };
        let child = self.subagent(session_id, &owner);
        let mut question = vec![
            ("sessionId", owner.into()),
            ("tool", tool.into()),
            ("callId", call_id.into()),
        ];
        question.extend(child.map(|child| ("childSessionId", child.into())));
        question.extend(reason.map(|reason| ("reason", reason.into())));
        match self.ask("approval/request", question, cancel) {
            Err(_) if cancel.is_cancelled() => ApprovalOutcome::Cancelled,
            Err(_) => ApprovalOutcome::Unavailable,
            Ok(answer) if !answer.is_object() && !answer.is_array() => ApprovalOutcome::Unavailable,
            Ok(answer) => match answer["outcome"].as_str() {
                Some("allowed-once") => ApprovalOutcome::AllowedOnce,
                Some("cancelled") => ApprovalOutcome::Cancelled,
                _ => ApprovalOutcome::Rejected,
            },
        }
    }
}

/// The browser of one session of Ubume's. Ubume runs it; the tools only ask.
pub struct SessionBrowser {
    pub link: Arc<Link>,
    pub session: String,
}

impl AskBrowser for SessionBrowser {
    fn execute(
        &self,
        session_id: &str,
        call_id: &str,
        tool: BrowserToolName,
        arguments: &Object,
        cancel: &CancelToken,
    ) -> Result<Value, String> {
        if session_id != self.session {
            return Ok(json!({
                "ok": false,
                "error": {
                    "code": "BROWSER_PERMISSION_DENIED",
                    "message": "This browser belongs to another agent.",
                },
            }));
        }
        let call = json!({ "sessionId": session_id, "callId": call_id });
        let mut question = call.clone();
        question["tool"] = tool.id().into();
        question["arguments"] = Value::Object(arguments.clone());
        let (answered, answer) = mpsc::channel();
        let reply = Box::new(move |reply| {
            let _ = answered.send(reply);
        });
        // Without the token: a cancelled action is still waited for until Ubume has ended it.
        let options = RequestOptions::default();
        let transport = &self.link.transport;
        transport.request("browser/execute", question, options, reply);
        // Asked for only now, so that Ubume knows the call when it is told to cancel it.
        let ubume = Arc::clone(transport);
        let told = cancel.on_cancel(move || ubume.notify("browser.cancel", call));
        let answer = answer.recv();
        cancel.remove(told);
        match answer {
            Ok(answer) => answer.map_err(|error| error.message),
            Err(_) => Err("JSON-RPC transport closed".to_string()),
        }
    }
}
