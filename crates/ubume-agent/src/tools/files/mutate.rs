//! `write` and `edit`. Reference: `dsh-tool-fs` `write.ts`, `edit.ts`, `sandbox.ts` and
//! `error.ts`.

use std::time::Instant;

use ubume_core::session::tool_details::{ToolChange, ToolKind};
use ubume_core::workspace::checkpoints::patch::create_two_files_patch;
use ubume_json::{Object, Value, json};

use super::{fs_error, resolve, schema, text};
use crate::fs::{self, FsError, FsErrorCode, FsTarget, Observation, local};
use crate::message::ToolSchema;
use crate::sandbox::{
    Escalation, SandboxPolicy, approve_escalation, denial_marker, escalation_hint,
    validate_escalation,
};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

/// The two arguments that ask for a wider mode.
fn escalation_fields(parameters: &mut Value) {
    let Some(properties) = parameters
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    properties.insert(
        "sandbox_permissions".into(),
        json!({
            "type": "string",
            "description": "The wider sandbox mode this file operation needs. Only valid as a \
                one-shot retry of an operation the sandbox just denied; requires justification \
                and user approval.",
            "enum": ["workspace-write", "danger-full-access"]
        }),
    );
    properties.insert(
        "justification".into(),
        json!({
            "type": "string",
            "description": "Required with sandbox_permissions: one sentence for the user \
                explaining why this exact file operation needs the wider access."
        }),
    );
}

/// The policy this one call runs under, after asking for approval of a wider one when the call
/// wants it. Nothing has been touched when this refuses.
fn call_policy(
    tool: &str,
    arguments: &Object,
    call: &ToolCall<'_>,
) -> Result<SandboxPolicy, ToolError> {
    let requested = text(arguments, "sandbox_permissions");
    let justification = text(arguments, "justification");
    validate_escalation(requested, justification)?;
    let session = call.session;
    let (Some(requested), Some(justification)) = (requested, justification) else {
        return Ok(session.policy.clone());
    };
    let mode = approve_escalation(
        Escalation {
            requested,
            justification,
            current: session.policy.mode,
            subject: "operation",
        },
        session.approver.as_ref(),
        &session.id,
        tool,
        call.id,
        call.cancel,
    )?;
    Ok(session.policy.with_mode(mode))
}

/// The target of a change: a relative path starts from the real workspace folder.
fn target(call: &ToolCall<'_>, policy: &SandboxPolicy, path: &str) -> Result<FsTarget, ToolError> {
    let root =
        fs::real_path(&policy.workspace_root).unwrap_or_else(|_| policy.workspace_root.clone());
    resolve(call.session, &root, path)
}

/// Words a refusal of a change for the model: a denial says how to ask for more, and the
/// failures that reading mends say so.
fn explain(mut error: FsError, policy: &SandboxPolicy) -> ToolError {
    match error.code {
        FsErrorCode::SandboxDenied => {
            error.message = format!(
                "{}\n{}",
                denial_marker(policy.mode),
                escalation_hint("operation")
            );
        }
        FsErrorCode::StaleVersion => error.message.push_str(" — re-read the file, then retry"),
        FsErrorCode::NotObserved => error.message.push_str(" — read the file, then retry"),
        _ => {}
    }
    fs_error(error)
}

/// What changed, as `structuredPatch` cuts it into hunks with three lines around each.
fn diffs(path: &str, before: &str, after: &str) -> Value {
    let patch = create_two_files_patch(
        "f",
        before,
        after,
        ("", ""),
        3,
        f64::INFINITY,
        &Instant::now,
    )
    .unwrap_or_default();
    let mut hunks: Vec<(Vec<&str>, Vec<&str>)> = Vec::new();
    for line in patch.split('\n') {
        if line.starts_with("@@") {
            hunks.push((Vec::new(), Vec::new()));
            continue;
        }
        let Some((old, new)) = hunks.last_mut() else {
            continue;
        };
        if let Some(removed) = line.strip_prefix('-') {
            old.push(removed);
        } else if let Some(added) = line.strip_prefix('+') {
            new.push(added);
        } else if let Some(context) = line.strip_prefix(' ') {
            old.push(context);
            new.push(context);
        }
    }
    hunks
        .into_iter()
        .map(|(old, new)| {
            let old = (!old.is_empty()).then(|| old.join("\n"));
            json!({ "path": path, "oldText": old, "newText": new.join("\n") })
        })
        .collect()
}

pub(super) struct Write(ToolSchema);

impl Write {
    pub(super) fn new() -> Write {
        let mut parameters = json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "Path to write, resolved by the filesystem backend."
                },
                "content": {
                    "type": "string",
                    "description": "Full UTF-8 text content to write."
                }
            },
            "required": ["file_path", "content"]
        });
        escalation_fields(&mut parameters);
        Write(schema(
            "write",
            "Create or fully replace a UTF-8 text file.",
            parameters,
        ))
    }
}

impl Tool for Write {
    fn schema(&self) -> &ToolSchema {
        &self.0
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let path = text(arguments, "file_path").unwrap_or_default();
        let content = text(arguments, "content").unwrap_or_default();
        if ubume_text::js::trim(path).is_empty() {
            return Err(ToolError::new("file_path must be a non-empty string"));
        }
        let policy = call_policy("write", arguments, call)?;
        let target = target(call, &policy, path)?;
        let session = call.session;
        let intent = session.observations.write_intent(&target);
        let written = local::write_file(
            &session.host,
            &target,
            content,
            &intent,
            &policy,
            call.cancel,
        )
        .map_err(|error| explain(error, &policy))?;
        session
            .observations
            .observe(&target, Observation::Present(written.version));
        let after = local::normalize_line_endings(content);
        let change = match &written.before {
            Some(before) => ToolChange::between(path, Some(before), Some(&after)),
            None if written.created => ToolChange::between(path, None, Some(&after)),
            // The file was there but too large to compare.
            None => ToolChange::unknown(path, ToolKind::Edit),
        };
        let changes = written
            .before
            .map_or_else(|| json!([]), |before| diffs(path, &before, &after));
        let did = if written.created {
            "Created"
        } else {
            "Updated"
        };
        let mut output = ToolOutput::text(format!(
            "<path>{}</path>\n<type>file</type>\n<content>\n{did} file\n</content>",
            target.display_path
        ));
        output.meta = Some(json!({ "diffs": changes }));
        output.details.changes = vec![change];
        Ok(output)
    }
}

pub(super) struct Edit(ToolSchema);

impl Edit {
    pub(super) fn new() -> Edit {
        let mut parameters = json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "Path to edit, resolved by the filesystem backend."
                },
                "old_string": {
                    "type": "string",
                    "description": "Literal text to replace. Must match exactly."
                },
                "new_string": {
                    "type": "string",
                    "description": "Literal replacement text. Use an empty string to delete the \
                        match."
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace all matches. Defaults to false; when false, \
                        old_string must appear exactly once."
                }
            },
            "required": ["file_path", "old_string", "new_string"]
        });
        escalation_fields(&mut parameters);
        Edit(schema(
            "edit",
            "Edit an existing UTF-8 text file by replacing literal text.",
            parameters,
        ))
    }
}

/// Replaces `old` in `content`, whose lines end in `\n`: once, or everywhere when asked.
fn replace(
    content: &str,
    old: &str,
    new: &str,
    everywhere: bool,
    path: &str,
) -> Result<String, FsError> {
    let old = local::normalize_line_endings(old);
    let new = local::normalize_line_endings(new);
    let found = content.matches(&old).count();
    if found == 0 {
        return Err(FsError::new(
            FsErrorCode::EditNotFound,
            format!("old_string was not found in \"{path}\""),
        ));
    }
    if !everywhere && found > 1 {
        return Err(FsError::new(
            FsErrorCode::AmbiguousEdit,
            format!(
                "old_string matched {found} times in \"{path}\"; provide a more specific \
                 old_string or set replace_all to true"
            ),
        ));
    }
    // The reference cannot build a longer string either.
    let grown = found.saturating_mul(new.len().saturating_sub(old.len()));
    if content.len().saturating_add(grown) > 0x1fff_ffe8 {
        return Err(FsError::new(FsErrorCode::IoError, "Invalid string length"));
    }
    Ok(content.replace(&old, &new))
}

impl Tool for Edit {
    fn schema(&self) -> &ToolSchema {
        &self.0
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let path = text(arguments, "file_path").unwrap_or_default();
        let old = text(arguments, "old_string").unwrap_or_default();
        let new = text(arguments, "new_string").unwrap_or_default();
        let everywhere = arguments
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ubume_text::js::trim(path).is_empty() {
            return Err(ToolError::new("file_path must be a non-empty string"));
        }
        if old.is_empty() {
            return Err(ToolError::new("old_string must be a non-empty string"));
        }
        if old == new {
            return Err(ToolError::new("old_string and new_string must differ"));
        }
        let policy = call_policy("edit", arguments, call)?;
        let target = target(call, &policy, path)?;
        let session = call.session;
        let shown = &target.display_path;
        let edited = session
            .observations
            .edit_version(&target)
            .and_then(|version| {
                local::edit_file(
                    &session.host,
                    &target,
                    &version,
                    &policy,
                    call.cancel,
                    |content| replace(content, old, new, everywhere, shown),
                )
            })
            .map_err(|error| explain(error, &policy))?;
        session
            .observations
            .observe(&target, Observation::Present(edited.version));
        let mut output = ToolOutput::text(if everywhere {
            format!(
                "The file {shown} has been updated. All occurrences were successfully replaced."
            )
        } else {
            format!("The file {shown} has been updated successfully.")
        });
        output.meta = Some(json!({ "diffs": diffs(path, &edited.before, &edited.after) }));
        output.details.changes = vec![ToolChange::between(
            path,
            Some(&edited.before),
            Some(&edited.after),
        )];
        Ok(output)
    }
}
