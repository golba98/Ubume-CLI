//! What an operation may write, and how a model asks for more. Reference: `dsh-sandbox`.
//!
//! The rules here are the whole of the file policy: the file tools check them themselves
//! ([`crate::fs::fence`]) and the shell sandbox is built from the same list of folders, so the
//! two cannot disagree. Whatever is not clearly allowed is refused.

pub mod shell;
mod sys;

use ubume_core::{CancelToken, Host};

ubume_core::string_enum! {
    /// How much an operation may write.
    pub enum SandboxMode {
        ReadOnly = "read-only",
        WorkspaceWrite = "workspace-write",
        DangerFullAccess = "danger-full-access",
    }
}

impl SandboxMode {
    /// The modes that allow strictly more than this one.
    pub const fn wider(self) -> &'static [SandboxMode] {
        match self {
            SandboxMode::ReadOnly => &[SandboxMode::WorkspaceWrite, SandboxMode::DangerFullAccess],
            SandboxMode::WorkspaceWrite => &[SandboxMode::DangerFullAccess],
            SandboxMode::DangerFullAccess => &[],
        }
    }

    /// The one of the two that allows less.
    pub fn narrower(self, other: SandboxMode) -> SandboxMode {
        if self.wider().contains(&other) {
            self
        } else {
            other
        }
    }
}

/// The policy one operation runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPolicy {
    pub mode: SandboxMode,
    /// The folder the session works in, absolute.
    pub workspace_root: String,
}

impl SandboxPolicy {
    pub fn new(mode: SandboxMode, workspace_root: String) -> SandboxPolicy {
        SandboxPolicy {
            mode,
            workspace_root,
        }
    }

    /// The same policy under another mode.
    pub fn with_mode(&self, mode: SandboxMode) -> SandboxPolicy {
        SandboxPolicy {
            mode,
            ..self.clone()
        }
    }

    /// The folders this policy allows writing under, with every link resolved and none twice:
    /// the workspace, `/tmp` and the system's temporary folder. Only `workspace-write` has any;
    /// the caller handles full access. A folder that does not exist keeps its spelling, which
    /// matches nothing until it does.
    pub fn writable_roots(&self, host: &Host) -> Vec<String> {
        if self.mode != SandboxMode::WorkspaceWrite {
            return Vec::new();
        }
        let mut roots = Vec::new();
        for root in [
            self.workspace_root.clone(),
            "/tmp".to_string(),
            ubume_core::terminal::external_editor::temp_dir(host),
        ] {
            let real = crate::fs::real_path(&root).unwrap_or(root);
            if !roots.contains(&real) {
                roots.push(real);
            }
        }
        roots
    }
}

/// The line that tells a model a write was refused by the policy.
pub fn denial_marker(mode: SandboxMode) -> String {
    format!("[sandbox: file access denied under {mode} mode]")
}

/// The line that tells a model how to ask for more. `subject` is `command` or `operation`.
pub fn escalation_hint(subject: &str) -> String {
    format!(
        "[sandbox: escalation available — retry this exact {subject} once with \
         sandbox_permissions (the narrowest wider mode that suffices) + justification; the \
         approval prompt asks the user]"
    )
}

/// The person's answer to a request for approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    /// Allowed, for this one operation.
    AllowedOnce,
    Rejected,
    Cancelled,
    /// Nobody could be asked.
    Unavailable,
}

/// Asks the person to approve something.
pub trait Approver: Send + Sync {
    /// Asks about the call `call_id` of `tool`, and waits for the answer.
    fn request(
        &self,
        session_id: &str,
        tool: &str,
        call_id: &str,
        reason: Option<&str>,
        cancel: &CancelToken,
    ) -> ApprovalOutcome;
}

/// Checks that the two escalation arguments of a call come together.
pub fn validate_escalation(
    sandbox_permissions: Option<&str>,
    justification: Option<&str>,
) -> Result<(), String> {
    match (sandbox_permissions, justification) {
        (Some(_), None) => {
            Err("invalid escalation: sandbox_permissions requires a justification".into())
        }
        (None, Some(_)) => Err(
            "invalid escalation: justification is only valid together with sandbox_permissions"
                .into(),
        ),
        (_, Some(text)) if ubume_text::js::trim(text).is_empty() => {
            Err("invalid justification: expected a non-empty sentence".into())
        }
        _ => Ok(()),
    }
}

/// A model's request to run one operation under a wider mode.
#[derive(Debug, Clone, Copy)]
pub struct Escalation<'a> {
    /// The `sandbox_permissions` argument, as given.
    pub requested: &'a str,
    pub justification: &'a str,
    /// The mode the call would run under otherwise.
    pub current: SandboxMode,
    /// `command` or `operation`.
    pub subject: &'a str,
}

/// Decides an escalation before anything runs. The person is asked only about a mode that is
/// strictly wider, and every answer but a clear yes is an error for the model.
pub fn approve_escalation(
    escalation: Escalation<'_>,
    approver: &dyn Approver,
    session_id: &str,
    tool: &str,
    call_id: &str,
    cancel: &CancelToken,
) -> Result<SandboxMode, String> {
    let Escalation {
        requested,
        justification,
        current,
        subject,
    } = escalation;
    let Some(mode) = SandboxMode::from_id(requested).filter(|mode| current.wider().contains(mode))
    else {
        return Err(format!(
            "sandbox escalation to \"{requested}\" is not strictly wider than this call's current \
             \"{current}\" mode"
        ));
    };
    let reason = format!("escalate sandbox to {mode}: {justification}");
    match approver.request(session_id, tool, call_id, Some(&reason), cancel) {
        ApprovalOutcome::AllowedOnce => Ok(mode),
        ApprovalOutcome::Rejected => Err(format!(
            "the user rejected escalating this {subject} to \"{mode}\""
        )),
        ApprovalOutcome::Cancelled => Err(format!(
            "approval for escalating to \"{mode}\" was cancelled"
        )),
        ApprovalOutcome::Unavailable => Err(format!(
            "sandbox escalation to \"{mode}\" requires approval, but no approval channel is \
             available"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct Answers(ApprovalOutcome, Mutex<Vec<String>>);

    impl Approver for Answers {
        fn request(
            &self,
            _session_id: &str,
            tool: &str,
            _call_id: &str,
            reason: Option<&str>,
            _cancel: &CancelToken,
        ) -> ApprovalOutcome {
            let asked = format!("{tool}: {}", reason.unwrap_or(""));
            self.1.lock().unwrap().push(asked);
            self.0
        }
    }

    fn ask(
        requested: &str,
        current: SandboxMode,
        answer: ApprovalOutcome,
    ) -> (Result<SandboxMode, String>, Vec<String>) {
        let approver = Answers(answer, Mutex::default());
        let escalation = Escalation {
            requested,
            justification: "because",
            current,
            subject: "command",
        };
        let token = CancelToken::new();
        let result = approve_escalation(escalation, &approver, "s", "bash", "c", &token);
        (result, approver.1.into_inner().unwrap())
    }

    #[test]
    fn only_a_strictly_wider_mode_reaches_the_person() {
        for current in SandboxMode::ALL {
            for requested in ["read-only", "workspace-write", "danger-full-access", "all"] {
                let (result, asked) = ask(requested, *current, ApprovalOutcome::AllowedOnce);
                let wider = SandboxMode::from_id(requested)
                    .is_some_and(|mode| current.wider().contains(&mode));
                assert_eq!(result.is_ok(), wider, "{current} to {requested}");
                assert_eq!(asked.len(), usize::from(wider), "{current} to {requested}");
            }
        }
    }

    #[test]
    fn everything_but_a_yes_refuses_the_escalation() {
        for (answer, wanted) in [
            (
                ApprovalOutcome::Rejected,
                "the user rejected escalating this command to \"danger-full-access\"",
            ),
            (
                ApprovalOutcome::Cancelled,
                "approval for escalating to \"danger-full-access\" was cancelled",
            ),
            (
                ApprovalOutcome::Unavailable,
                "sandbox escalation to \"danger-full-access\" requires approval, but no approval \
                 channel is available",
            ),
        ] {
            let (result, asked) = ask("danger-full-access", SandboxMode::WorkspaceWrite, answer);
            assert_eq!(result.unwrap_err(), wanted);
            assert_eq!(
                asked,
                ["bash: escalate sandbox to danger-full-access: because"]
            );
        }
    }

    #[test]
    fn the_escalation_arguments_come_together() {
        assert!(validate_escalation(None, None).is_ok());
        assert!(validate_escalation(Some("workspace-write"), Some("to build")).is_ok());
        assert!(validate_escalation(Some("workspace-write"), None).is_err());
        assert!(validate_escalation(None, Some("to build")).is_err());
        assert!(validate_escalation(Some("workspace-write"), Some(" \n")).is_err());
    }

    #[test]
    fn only_workspace_write_has_writable_folders() {
        let folder = tempfile::tempdir().unwrap();
        let host = Host::current();
        let policy = |mode| SandboxPolicy::new(mode, folder.path().to_string_lossy().into_owned());
        assert!(
            policy(SandboxMode::ReadOnly)
                .writable_roots(&host)
                .is_empty()
        );
        let real = crate::fs::real_path(&folder.path().to_string_lossy()).unwrap();
        let roots = policy(SandboxMode::WorkspaceWrite).writable_roots(&host);
        assert_eq!(roots[0], real);
        assert!(roots.len() <= 3);
    }
}
