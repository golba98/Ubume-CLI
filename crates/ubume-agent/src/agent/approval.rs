//! Asking the person, with both the question and the answer in the session's log.
//! Reference: `dsh-user-approval`.

use std::sync::Arc;

use ubume_core::CancelToken;
use ubume_json::{Object, Value};

use crate::config::ApprovalPolicy;
use crate::event::NewEvent;
use crate::sandbox::{ApprovalOutcome, Approver};
use crate::session::LiveSession;

/// Asks on behalf of one session.
pub struct LoggedApprover {
    session: Arc<LiveSession>,
    policy: ApprovalPolicy,
    /// Who puts the question to the person.
    person: Arc<dyn Approver>,
}

impl LoggedApprover {
    pub fn new(
        session: Arc<LiveSession>,
        policy: ApprovalPolicy,
        person: Arc<dyn Approver>,
    ) -> LoggedApprover {
        LoggedApprover {
            session,
            policy,
            person,
        }
    }

    fn log(&self, kind: &'static str, fields: Vec<(&str, Value)>) -> bool {
        let fields = fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value));
        let data = Value::Object(fields.collect::<Object>());
        self.session.append(NewEvent::new(kind, data)).is_ok()
    }
}

impl Approver for LoggedApprover {
    fn request(
        &self,
        session_id: &str,
        tool: &str,
        call_id: &str,
        reason: Option<&str>,
        cancel: &CancelToken,
    ) -> ApprovalOutcome {
        let id = uuid::Uuid::new_v4().to_string();
        let mut asked = vec![
            ("id", id.as_str().into()),
            ("toolName", tool.into()),
            ("callId", call_id.into()),
        ];
        asked.extend(reason.map(|reason| ("reason", reason.into())));
        if !self.log("approval/asked", asked) {
            return ApprovalOutcome::Unavailable;
        }
        let outcome = if cancel.is_cancelled() {
            ApprovalOutcome::Cancelled
        } else if self.policy == ApprovalPolicy::Never {
            ApprovalOutcome::Rejected
        } else {
            let person = &self.person;
            let answer = person.request(session_id, tool, call_id, reason, cancel);
            // An answer that comes together with the cancellation is no permission any more.
            if cancel.is_cancelled() {
                ApprovalOutcome::Cancelled
            } else {
                answer
            }
        };
        let name = match outcome {
            ApprovalOutcome::AllowedOnce => "allowed-once",
            ApprovalOutcome::Rejected => "rejected",
            ApprovalOutcome::Cancelled => "cancelled",
            ApprovalOutcome::Unavailable => "unavailable",
        };
        let decided = vec![("id", id.into()), ("outcome", name.into())];
        if !self.log("approval/decided", decided) {
            return ApprovalOutcome::Unavailable;
        }
        outcome
    }
}
