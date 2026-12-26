//! Shared checks for tool approvals: which choices a request offers and which one an answer
//! selects. Row positions in the prompt never cross this boundary; actions are matched by
//! their stable ids.

use std::collections::HashSet;

use ubume_text::js;

use super::types::{
    ToolApprovalAction, ToolApprovalDecision, ToolApprovalRequest, ToolApprovalResult,
};

/// The identity an answer must carry to apply to `request`. A request without one, or with
/// an empty one, is given a fresh random id, stored in the request so every later call, and
/// every copy made after it, agrees. A provider that matches answers against its own copy
/// must call this before handing the request over.
pub fn tool_approval_request_id(request: &mut ToolApprovalRequest) -> String {
    match &request.request_id {
        Some(id) if !id.is_empty() => id.clone(),
        _ => {
            let id = uuid::Uuid::new_v4().to_string();
            request.request_id = Some(id.clone());
            id
        }
    }
}

fn action(id: &str, label: &str, decision: ToolApprovalDecision) -> ToolApprovalAction {
    ToolApprovalAction {
        id: id.to_string(),
        label: label.to_string(),
        decision,
    }
}

fn blank(text: &str) -> bool {
    js::trim(text).is_empty()
}

/// The choices a request offers: the provider's own list when it gives one, otherwise the
/// established allow once, allow this exact action for the run (not outside the workspace
/// or where the provider forbids it) and deny. An invalid request or list offers nothing,
/// so the request fails closed.
pub fn tool_approval_actions(request: &ToolApprovalRequest) -> Vec<ToolApprovalAction> {
    if blank(&request.tool) || blank(&request.signature) {
        return Vec::new();
    }
    let outside = request.outside_workspace == Some(true);
    let run_forbidden = request.allow_for_run == Some(false) || outside;
    let actions = match &request.actions {
        Some(actions) => actions.clone(),
        None => {
            let mut actions = vec![action(
                "allow-once",
                "Allow once",
                ToolApprovalDecision::AllowOnce,
            )];
            if !run_forbidden {
                actions.push(action(
                    "allow-for-run",
                    "Allow this exact action for this run",
                    ToolApprovalDecision::AllowForRun,
                ));
            }
            actions.push(action("deny", "Deny", ToolApprovalDecision::Deny));
            actions
        }
    };
    let mut ids = HashSet::new();
    for action in &actions {
        if blank(&action.id)
            || blank(&action.label)
            || ids.contains(action.id.as_str())
            || (action.decision == ToolApprovalDecision::AllowForRun && run_forbidden)
        {
            return Vec::new();
        }
        ids.insert(action.id.as_str());
    }
    actions
}

/// The action an answer selects, or `None` when it selects nothing that is offered: an
/// unknown action, a plain decision that more than one action shares, or a selection made
/// for a different request. Every such answer is a denial.
pub fn selected_tool_approval_action(
    request: &ToolApprovalRequest,
    result: &ToolApprovalResult,
) -> Option<ToolApprovalAction> {
    let actions = tool_approval_actions(request);
    match result {
        ToolApprovalResult::Decision(decision) => {
            let mut matches = actions
                .into_iter()
                .filter(|action| action.decision == *decision);
            match (matches.next(), matches.next()) {
                (Some(only), None) => Some(only),
                _ => None,
            }
        }
        ToolApprovalResult::Selection(selection) => {
            if request.request_id.as_deref() != Some(selection.request_id.as_str()) {
                return None;
            }
            let wanted = selection.action_id.as_deref()?;
            actions.into_iter().find(|action| action.id == wanted)
        }
    }
}
