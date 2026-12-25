//! What a session may do, as its log records it. Reference: `dsh-permission-presets`.

use ubume_json::{Value, json};

use crate::config::ApprovalPolicy;
use crate::event::NewEvent;
use crate::sandbox::SandboxMode;
use crate::session::{LiveSession, SessionError, SessionLog};

/// The policy that goes with a mode chosen in Ubume.
fn usual_policy(mode: SandboxMode) -> ApprovalPolicy {
    match mode {
        SandboxMode::ReadOnly | SandboxMode::WorkspaceWrite => ApprovalPolicy::Ask,
        SandboxMode::DangerFullAccess => ApprovalPolicy::Never,
    }
}

/// `key` of the last entry of `kind`.
pub fn last<'a>(log: &'a SessionLog, kind: &str, key: &str) -> Option<&'a str> {
    let mut events = log.events().iter().rev();
    events.find(|event| event.kind == kind)?.data[key].as_str()
}

/// Completes what the log says about the session's permissions, and returns what it may do:
/// what the log says or what this runtime was started with, whichever allows less.
pub fn settle(
    session: &LiveSession,
    mode: SandboxMode,
    policy: ApprovalPolicy,
) -> Result<(SandboxMode, ApprovalPolicy), SessionError> {
    let (preset, logged_mode, logged_policy) = session.with_log(|log| {
        (
            last(log, "permission/preset", "preset").is_some(),
            last(log, "sandbox/mode", "mode").map(SandboxMode::from_id),
            last(log, "approval/policy", "policy").map(ApprovalPolicy::from_id),
        )
    });
    let unknown = |what| SessionError::Failed(format!("the session's log names an unknown {what}"));
    let logged_mode = logged_mode
        .map(|mode| mode.ok_or_else(|| unknown("sandbox mode")))
        .transpose()?;
    let logged_policy = logged_policy
        .map(|policy| policy.ok_or_else(|| unknown("approval policy")))
        .transpose()?;
    let log = |kind, data: Value| session.append(NewEvent::new(kind, data)).map(drop);
    let effective_mode = logged_mode.unwrap_or(mode);
    let effective_policy = logged_policy.unwrap_or(policy);
    if !preset && usual_policy(effective_mode) == effective_policy {
        log(
            "permission/preset",
            json!({ "preset": effective_mode.id() }),
        )?;
    }
    if logged_mode.is_none() {
        log("sandbox/mode", json!({ "mode": mode.id() }))?;
    }
    if logged_policy.is_none() {
        log("approval/policy", json!({ "policy": policy.id() }))?;
    }
    let mode = mode.narrower(effective_mode);
    let never = [policy, effective_policy].contains(&ApprovalPolicy::Never);
    let policy = if never {
        ApprovalPolicy::Never
    } else {
        ApprovalPolicy::Ask
    };
    Ok((mode, policy))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ubume_core::{Host, ManualClock};

    use super::*;
    use crate::event::{SESSION_FORMAT_VERSION, SessionHeader};
    use crate::session::JsonlStore;

    fn session(home: &tempfile::TempDir) -> LiveSession {
        let folder = home.path().to_str().unwrap();
        let header = SessionHeader {
            version: SESSION_FORMAT_VERSION,
            id: "s".into(),
            created_at: 0.0,
            cwd: None,
            parent_session: None,
            seed_length: None,
            origin: None,
            delegation_depth: Some(0),
            agent_preset: None,
        };
        let store = Arc::new(JsonlStore::new(&Host::current(), folder));
        LiveSession::create(store, header, Arc::new(ManualClock::new(0.0))).unwrap()
    }

    fn entries(session: &LiveSession) -> Vec<(String, String)> {
        let text = |event: &crate::event::Event| {
            let data = ubume_json::stringify(&event.data);
            (event.kind.clone(), data)
        };
        session.with_log(|log| log.events().iter().map(text).collect())
    }

    #[test]
    fn a_new_session_records_what_it_was_started_with() {
        let home = tempfile::tempdir().unwrap();
        let session = session(&home);
        let settled = settle(&session, SandboxMode::ReadOnly, ApprovalPolicy::Ask).unwrap();
        assert_eq!(settled, (SandboxMode::ReadOnly, ApprovalPolicy::Ask));
        let expected = [
            ("permission/preset", r#"{"preset":"read-only"}"#),
            ("sandbox/mode", r#"{"mode":"read-only"}"#),
            ("approval/policy", r#"{"policy":"ask"}"#),
        ];
        assert_eq!(
            entries(&session),
            expected.map(|(a, b)| (a.into(), b.into()))
        );
        // A second look adds nothing.
        settle(&session, SandboxMode::ReadOnly, ApprovalPolicy::Ask).unwrap();
        assert_eq!(entries(&session).len(), 3);
    }

    #[test]
    fn neither_the_log_nor_the_start_can_widen_the_other() {
        use ApprovalPolicy::{Ask, Never};
        use SandboxMode::{DangerFullAccess, ReadOnly, WorkspaceWrite};
        for (logged, started, expected) in [
            ((ReadOnly, Ask), (WorkspaceWrite, Ask), (ReadOnly, Ask)),
            ((WorkspaceWrite, Ask), (ReadOnly, Ask), (ReadOnly, Ask)),
            (
                (DangerFullAccess, Never),
                (ReadOnly, Ask),
                (ReadOnly, Never),
            ),
            (
                (WorkspaceWrite, Never),
                (DangerFullAccess, Ask),
                (WorkspaceWrite, Never),
            ),
            (
                (ReadOnly, Ask),
                (DangerFullAccess, Never),
                (ReadOnly, Never),
            ),
        ] {
            let home = tempfile::tempdir().unwrap();
            let session = session(&home);
            settle(&session, logged.0, logged.1).unwrap();
            assert_eq!(settle(&session, started.0, started.1).unwrap(), expected);
        }
    }

    #[test]
    fn an_unknown_mode_in_the_log_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let session = session(&home);
        let entry = NewEvent::new("sandbox/mode", json!({ "mode": "everything" }));
        // Either the log refuses it, or the session does not start with it.
        if session.append(entry).is_ok() {
            settle(&session, SandboxMode::ReadOnly, ApprovalPolicy::Ask).unwrap_err();
        }
    }
}
