//! `ubume sessions list | show ID | transcript ID | diff ID [--turn N] [--file PATH]`.
//!
//! Read-only views over the saved conversations of a workspace, in the same store the
//! interactive app uses. `diff` rebuilds patches from the file checkpoints that headless and
//! interactive runs record before and after each turn. Without `--turn`, it spans the first
//! checkpoint to the latest boundary.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use ubume_json::{Object, Value, json};

use crate::headless::command_result::{CommandError, CommandFailure, CommandOutcome, usage_error};
use crate::host::Host;
use crate::session::workbench::inspection_entries;
use crate::time::Zone;
use crate::workspace::checkpoints::CheckpointStore;
use crate::workspace::conversation_store::{
    ConversationMetadata, ConversationRecord, ConversationStore, metadata_value,
    present_metadata_keys,
};
use crate::workspace::ownership::inspect_ownership;

const SESSION_ACTIONS: [&str; 4] = ["list", "show", "transcript", "diff"];

/// Saved session ids; validating them also keeps the id from escaping the data folder as a
/// path.
static SESSION_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^chat_[A-Za-z0-9-]+$").expect("a valid session id pattern"));
/// A positive turn number, without leading zeros.
static TURN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[1-9][0-9]*$").expect("a valid turn pattern"));

/// True when a file restore for `session_id` was interrupted and still has a journal on disk.
pub fn has_pending_restore(host: &Host, data_root: &str, session_id: &str) -> bool {
    Path::new(&host.join(&[data_root, "checkpoints", session_id, "restore.json"])).exists()
}

/// The parsed inspection arguments of `sessions`: the `[action, id]` positionals and the
/// `--turn` and `--file` values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionsArgs {
    /// The words after `sessions`, in order.
    pub positional: Vec<String>,
    /// Option values by flag, such as `--turn` → `2`.
    pub values: HashMap<String, String>,
}

/// What a `sessions` command reads.
pub struct SessionsCommandScope<'a> {
    /// The paths, environment and platform of this process.
    pub host: &'a Host,
    /// The resolved workspace folder.
    pub workspace: &'a str,
    /// The workspace's data folder (read-only resolution).
    pub data_root: &'a str,
    /// The workspace's conversation store.
    pub store: &'a mut ConversationStore,
    /// The parsed arguments.
    pub args: &'a SessionsArgs,
    /// The time zone transcript times are shown in.
    pub zone: Zone,
}

/// Metadata as the reference's object holds it: keys in the order the store read them, with
/// a workspace root the store added after them. `order` is the store's record of that order.
fn metadata_object(metadata: &ConversationMetadata, order: Option<&[&'static str]>) -> Object {
    let order = match order {
        Some(order) => order.to_vec(),
        None => present_metadata_keys(metadata),
    };
    match metadata_value(metadata, &order) {
        Value::Object(object) => object,
        _ => Object::new(),
    }
}

fn list_sessions(store: &mut ConversationStore) -> CommandOutcome {
    let sessions = store.list();
    let data: Vec<Value> = sessions
        .iter()
        .map(|session| {
            let order = store.listed_key_order(&session.metadata.id);
            Value::Object(metadata_object(&session.metadata, order))
        })
        .collect();
    let human = if sessions.is_empty() {
        "No saved sessions.".to_string()
    } else {
        sessions
            .iter()
            .map(|session| {
                let metadata = &session.metadata;
                let provider_id = metadata.provider_id.as_deref().unwrap_or("null");
                let provider = match &metadata.local_backend {
                    Some(backend) => format!("{provider_id}:{backend}"),
                    None => provider_id.to_string(),
                };
                format!(
                    "{}  {}  {provider}/{}  {}",
                    metadata.id, metadata.updated_at, metadata.model_id, metadata.title
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    CommandOutcome::with_human(Value::Array(data), human)
}

/// Builds the patch set for `sessions diff`.
///
/// Without `--turn`, the range runs from the first checkpoint's "before" to the restored
/// boundary (if the user restored files in the app) or the last checkpoint's "after". With
/// `--turn`, it is that turn's own before and after.
fn diff_session(
    scope: &SessionsCommandScope<'_>,
    id: &str,
    record: &ConversationRecord,
) -> Result<CommandOutcome, CommandFailure> {
    let checkpoints = record
        .session
        .as_ref()
        .map_or(&[][..], |session| &session.checkpoints[..]);
    let turn = scope.args.values.get("--turn").map(String::as_str);
    if let Some(turn) = turn
        && !TURN.is_match(turn)
    {
        return Err(usage_error("--turn must be a positive turn number.").into());
    }

    let selected = match turn {
        Some(turn) => {
            // A digit string reads as the nearest double, as `Number(turn)` does.
            let number: f64 = turn.parse().unwrap_or(f64::NAN);
            let found = checkpoints
                .iter()
                .find(|point| point.turn_id as f64 == number);
            match found {
                Some(point) => Some(point),
                None => {
                    return Err(
                        CommandError::new(format!("Turn {turn} has no file checkpoint.")).into(),
                    );
                }
            }
        }
        None => None,
    };
    let before = selected
        .map(|point| &point.before)
        .or_else(|| checkpoints.first().map(|point| &point.before));
    let after = match selected {
        Some(point) => point.after.as_ref(),
        None => record
            .session
            .as_ref()
            .and_then(|session| session.restored_file_boundary.as_ref())
            .or_else(|| checkpoints.last().and_then(|point| point.after.as_ref())),
    };
    let (Some(before), Some(after)) = (before, after) else {
        return Err(CommandError::new(
            "No finalized file checkpoint is available for this selection.",
        )
        .into());
    };

    let store = CheckpointStore::new(scope.host, scope.workspace, id, Some(scope.data_root))?;
    let paths = store.changed(before, after);
    let file = scope
        .args
        .values
        .get("--file")
        .map(String::as_str)
        .filter(|file| !file.is_empty());
    if let Some(file) = file
        && !paths.iter().any(|path| path == file)
    {
        return Err(CommandError::new(format!("No recorded change for {file}.")).into());
    }

    let selected_paths: Vec<String> = match file {
        Some(file) => vec![file.to_string()],
        None => paths,
    };
    let mut patches: Vec<(String, String)> = Vec::new();
    for path in selected_paths {
        let patch = store.patch(before, after, &path)?;
        patches.push((path, patch));
    }

    let mut seen: HashSet<&str> = HashSet::new();
    let skipped: Vec<Value> = before
        .skipped
        .iter()
        .chain(&after.skipped)
        .filter(|path| seen.insert(path.as_str()))
        .map(|path| Value::String(path.clone()))
        .collect();
    let human = patches
        .iter()
        .map(|(_, patch)| patch.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let data = json!({
        "complete": before.complete && after.complete,
        "skipped": skipped,
        "patches": patches
            .iter()
            .map(|(path, patch)| json!({ "path": path, "patch": patch }))
            .collect::<Vec<_>>(),
    });
    Ok(CommandOutcome::with_human(
        data,
        if human.is_empty() {
            "No supported text-file changes.".to_string()
        } else {
            human
        },
    ))
}

fn show_session(
    scope: &SessionsCommandScope<'_>,
    id: &str,
    record: &ConversationRecord,
) -> Result<CommandOutcome, CommandFailure> {
    let host = scope.host;
    let location = scope.store.location(id)?;
    let mut object = metadata_object(&record.metadata, scope.store.loaded_key_order(id));
    let session = record.session.as_ref();
    let inspection = inspect_ownership(host, scope.workspace, id)?;
    // The owner is shown as its file holds it, every key included.
    let owner = inspection.owner_record.map_or(Value::Null, Value::Object);
    object.insert("storage".into(), Value::String(location));
    object.insert(
        "draft".into(),
        Value::String(
            session
                .map(|session| session.draft.clone())
                .unwrap_or_default(),
        ),
    );
    object.insert(
        "queuedPrompts".into(),
        Value::from(session.map_or(0, |session| session.queue.len())),
    );
    object.insert(
        "checkpoints".into(),
        Value::from(session.map_or(0, |session| session.checkpoints.len())),
    );
    object.insert(
        "ownership".into(),
        json!({ "locked": inspection.locked, "owner": owner }),
    );
    object.insert(
        "pendingRecovery".into(),
        Value::Bool(has_pending_restore(host, scope.data_root, id)),
    );
    Ok(CommandOutcome::result(Value::Object(object)))
}

fn transcript(record: &ConversationRecord, zone: Zone) -> CommandOutcome {
    // Sessions saved before workbench snapshots existed only have messages.
    let entries: Vec<(String, String, String)> = match &record.session {
        Some(session) => inspection_entries(&session.events, zone)
            .into_iter()
            .map(|entry| (entry.id, entry.title, entry.details))
            .collect(),
        None => record
            .messages
            .iter()
            .enumerate()
            .map(|(index, message)| {
                let details = [
                    Some(message.content.as_str()),
                    message.activity_summary.as_deref(),
                ]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
                (index.to_string(), message.role.to_string(), details)
            })
            .collect(),
    };
    let human = entries
        .iter()
        .map(|(_, title, details)| format!("{title}\n{details}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let data = entries
        .into_iter()
        .map(|(id, title, details)| json!({ "id": id, "title": title, "details": details }))
        .collect();
    CommandOutcome::with_human(Value::Array(data), human)
}

/// Runs a `sessions` action.
///
/// A malformed action, id or option is a usage error (exit 2); a session that cannot be
/// loaded or has no matching checkpoint is exit 3.
pub fn run_sessions_command(
    scope: SessionsCommandScope<'_>,
) -> Result<CommandOutcome, CommandFailure> {
    let args = scope.args;
    let positional = &args.positional;
    let action = positional.first().map(String::as_str);
    let id = positional.get(1).map(String::as_str);
    let needs_id = action != Some("list");
    let has_id = id.is_some_and(|id| !id.is_empty());
    if positional.len() > 2
        || !SESSION_ACTIONS.contains(&action.unwrap_or(""))
        || (if needs_id { !has_id } else { has_id })
    {
        return Err(usage_error("Use sessions list, show ID, transcript ID, or diff ID.").into());
    }
    if action != Some("diff")
        && (args.values.contains_key("--turn") || args.values.contains_key("--file"))
    {
        return Err(usage_error("--turn and --file apply only to sessions diff.").into());
    }

    if action == Some("list") {
        return Ok(list_sessions(scope.store));
    }

    // The usage check above requires an id for every action except list.
    let session_id = id.unwrap_or_default().to_string();
    if !SESSION_ID.is_match(&session_id) {
        return Err(usage_error("Invalid session ID.").into());
    }
    let Some(record) = scope.store.load(&session_id) else {
        return Err(CommandError::new(format!("Session {session_id} could not be loaded.")).into());
    };

    match action {
        Some("show") => show_session(&scope, &session_id, &record),
        Some("transcript") => Ok(transcript(&record, scope.zone)),
        _ => diff_session(&scope, &session_id, &record),
    }
}
