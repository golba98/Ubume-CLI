//! The workbench half of a saved conversation: the transcript, the composer's draft and
//! history, the attachments, the prompt queue and the file checkpoints.
//!
//! A snapshot arrives as untyped JSON inside a saved conversation, so [`parse_workbench`] is
//! the gate that decides whether it can be loaded. It is deliberately strict: every family of
//! fields must be valid or the whole snapshot is refused. The UI state and the plan are the
//! exception: a value that cannot survive a restart falls back to idle instead, so a partly
//! understood snapshot still restores its transcript.
//!
//! Keys this version does not know survive a load and a save, at any depth, in
//! [`WorkbenchSnapshot::unknown`]; so a snapshot written by a newer version keeps its extra
//! data when this one saves it again.

use indexmap::IndexMap;
use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::plan_flow::PlanFlowState;
use super::prompt_queue::QueuedPrompt;
use super::types::{StreamStatus, TimelineEvent, ToolStatus, UiState};
use crate::provider_runtime::types::ProviderImageAttachment;
use crate::session::types::RunStatus;
use crate::workspace::checkpoints::{FileBoundary, FileCheckpoint};

/// A text file attached to a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileAttachment {
    /// The file's path within the workspace.
    pub path: String,
    /// The file's text; absent until the file has been read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// The SHA-256 of the file's bytes, in lowercase hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

/// The workbench as it is saved with a conversation.
///
/// It is read with [`parse_workbench`] (or through `Deserialize`, which applies the same
/// checks) and written through `Serialize`, which puts back the keys kept in `unknown`.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkbenchSnapshot {
    /// The format version; always 1.
    pub version: u64,
    pub events: Vec<TimelineEvent>,
    pub ui_state: UiState,
    pub plan: PlanFlowState,
    /// The composer's unsent text.
    pub draft: String,
    /// The cursor's position in the draft, counted in UTF-16 units.
    pub cursor: u64,
    /// Earlier prompts the composer can recall.
    pub history: Vec<String>,
    /// Large pastes, each under the placeholder that stands for it in the composer. A
    /// placeholder used more than once holds one text per use.
    pub pastes: Vec<(String, Vec<String>)>,
    /// Attached images, each under its placeholder.
    pub images: Vec<(String, ProviderImageAttachment)>,
    /// Attached files, each under its placeholder.
    pub files: Vec<(String, FileAttachment)>,
    pub queue: Vec<QueuedPrompt>,
    pub checkpoints: Vec<FileCheckpoint>,
    /// The files as they were left by the last restore, when there was one.
    pub restored_file_boundary: Option<FileBoundary>,
    /// Keys the loaded snapshot held that this version does not model, written back on save.
    /// Carry it into the next snapshot built for the same conversation; a new snapshot starts
    /// with the default, which holds nothing.
    pub unknown: UnknownFields,
}

/// The snapshot's modelled fields, as they are written.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FieldsRef<'a> {
    version: u64,
    events: &'a [TimelineEvent],
    ui_state: &'a UiState,
    plan: &'a PlanFlowState,
    draft: &'a str,
    cursor: u64,
    history: &'a [String],
    pastes: &'a [(String, Vec<String>)],
    images: &'a [(String, ProviderImageAttachment)],
    files: &'a [(String, FileAttachment)],
    queue: &'a [QueuedPrompt],
    checkpoints: &'a [FileCheckpoint],
    #[serde(skip_serializing_if = "Option::is_none")]
    restored_file_boundary: Option<&'a FileBoundary>,
}

/// The snapshot's modelled fields, as they are read.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fields {
    version: u64,
    events: Vec<TimelineEvent>,
    ui_state: UiState,
    plan: PlanFlowState,
    draft: String,
    cursor: u64,
    history: Vec<String>,
    pastes: Vec<(String, Vec<String>)>,
    images: Vec<(String, ProviderImageAttachment)>,
    files: Vec<(String, FileAttachment)>,
    queue: Vec<QueuedPrompt>,
    checkpoints: Vec<FileCheckpoint>,
    #[serde(default)]
    restored_file_boundary: Option<FileBoundary>,
}

impl WorkbenchSnapshot {
    fn fields(&self) -> FieldsRef<'_> {
        FieldsRef {
            version: self.version,
            events: &self.events,
            ui_state: &self.ui_state,
            plan: &self.plan,
            draft: &self.draft,
            cursor: self.cursor,
            history: &self.history,
            pastes: &self.pastes,
            images: &self.images,
            files: &self.files,
            queue: &self.queue,
            checkpoints: &self.checkpoints,
            restored_file_boundary: self.restored_file_boundary.as_ref(),
        }
    }

    /// The snapshot as the JSON value that is saved, with the unknown keys put back.
    pub fn to_json(&self) -> Result<Value, String> {
        let mut value = ubume_json::to_value(&self.fields())?;
        self.unknown.apply(&mut value);
        Ok(value)
    }
}

impl Serialize for WorkbenchSnapshot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json()
            .map_err(S::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WorkbenchSnapshot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        parse_workbench_detailed(&value).map_err(|rejection| D::Error::custom(rejection.message()))
    }
}

// ─── Unknown keys ──────────────────────────────────────────────────────────────────────────

/// Keys a loaded snapshot held that the typed model does not, at every depth, so they can be
/// written back unchanged.
///
/// They are found by comparing the JSON that was read with the JSON the typed model writes
/// for it. Array elements are matched by identity rather than position (their `id`, or the
/// placeholder of a `[placeholder, value]` entry, else their index), so the keys of an event
/// or a queued prompt follow it when the list is cut, filtered or grown. An object with a
/// `kind` or `type` gets its keys back only while that tag is unchanged, so a UI state or plan
/// replaced by one of another kind starts clean. A key the model writes although the original
/// left it out is dropped again on save while it still holds the value it was given on load.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UnknownFields {
    root: Option<UnknownNode>,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct UnknownNode {
    /// The object's `kind` or `type` tag when it was read.
    tag: Option<(String, Value)>,
    /// Keys the model does not hold, with their values.
    extra: Object,
    /// Keys the model added, with the value it gave them.
    added: Object,
    /// Changes deeper inside an object, by key.
    fields: IndexMap<String, UnknownNode>,
    /// Changes inside array elements, by element identity.
    items: IndexMap<String, UnknownNode>,
}

impl UnknownNode {
    fn is_empty(&self) -> bool {
        self.extra.is_empty()
            && self.added.is_empty()
            && self.fields.is_empty()
            && self.items.is_empty()
    }
}

/// A stable name for each element of an array: its `id`, its placeholder, or its index,
/// numbered when the same name repeats.
fn element_identities(items: &[Value]) -> Vec<String> {
    let mut seen: IndexMap<String, usize> = IndexMap::new();
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let base = match item {
                Value::Object(map) if map.contains_key("id") => {
                    format!("id:{}", ubume_json::stringify(&map["id"]))
                }
                Value::Array(entry) if matches!(entry.first(), Some(Value::String(_))) => {
                    format!("entry:{}", ubume_json::stringify(&entry[0]))
                }
                _ => format!("index:{index}"),
            };
            let count = seen.entry(base.clone()).or_insert(0);
            *count += 1;
            format!("{base}#{count}")
        })
        .collect()
}

fn capture(read: &Value, written: &Value) -> Option<UnknownNode> {
    let mut node = UnknownNode::default();
    match (read, written) {
        (Value::Object(read), Value::Object(written)) => {
            node.tag = ["kind", "type"]
                .into_iter()
                .find_map(|key| read.get(key).map(|value| (key.to_string(), value.clone())));
            for (key, value) in read {
                match written.get(key) {
                    None => {
                        node.extra.insert(key.clone(), value.clone());
                    }
                    Some(written) => {
                        if let Some(child) = capture(value, written) {
                            node.fields.insert(key.clone(), child);
                        }
                    }
                }
            }
            for (key, value) in written {
                if !read.contains_key(key) {
                    node.added.insert(key.clone(), value.clone());
                }
            }
        }
        (Value::Array(read), Value::Array(written)) => {
            let identities = element_identities(read);
            for ((identity, read), written) in identities.into_iter().zip(read).zip(written) {
                if let Some(child) = capture(read, written) {
                    node.items.insert(identity, child);
                }
            }
        }
        _ => {}
    }
    (!node.is_empty()).then_some(node)
}

fn apply(value: &mut Value, node: &UnknownNode) {
    match value {
        Value::Object(map) => {
            if let Some((key, tag)) = &node.tag
                && map.get(key) != Some(tag)
            {
                return;
            }
            for (key, given) in &node.added {
                if map.get(key) == Some(given) {
                    map.shift_remove(key);
                }
            }
            for (key, extra) in &node.extra {
                if !map.contains_key(key) {
                    map.insert(key.clone(), extra.clone());
                }
            }
            for (key, child) in &node.fields {
                if let Some(value) = map.get_mut(key) {
                    apply(value, child);
                }
            }
        }
        Value::Array(items) => {
            let identities = element_identities(items);
            for (identity, item) in identities.iter().zip(items.iter_mut()) {
                if let Some(child) = node.items.get(identity) {
                    apply(item, child);
                }
            }
        }
        _ => {}
    }
}

impl UnknownFields {
    /// Whether the loaded snapshot held nothing the model does not.
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// Puts the unknown keys back into `value`, a snapshot as the typed model writes it.
    pub fn apply(&self, value: &mut Value) {
        if let Some(root) = &self.root {
            apply(value, root);
        }
    }
}

// ─── Shape checks on untyped JSON ──────────────────────────────────────────────────────────

fn record(value: Option<&Value>) -> Option<&Object> {
    value.and_then(Value::as_object)
}

fn is_string(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::String(_)))
}

fn is_number(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Number(_)))
}

fn is_boolean(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(_)))
}

/// `Number.isInteger(value)`.
fn is_integer(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(number)) => {
            number.is_i64()
                || number.is_u64()
                || number
                    .as_f64()
                    .is_some_and(|value| value.is_finite() && value.fract() == 0.0)
        }
        _ => false,
    }
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn strings(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn one_of(value: Option<&Value>, allowed: &[&str]) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| allowed.contains(&text))
}

/// Every element of an array satisfies `check`; false when the value is not an array.
fn every(value: Option<&Value>, check: impl Fn(&Value) -> bool) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().all(check))
}

/// `!value` in JavaScript, for JSON values.
fn is_falsy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Bool(flag)) => !flag,
        Some(Value::Number(number)) => number.as_f64().is_none_or(|value| value == 0.0),
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => false,
    }
}

/// A `[placeholder, value]` registry entry.
fn registry_entry(value: &Value) -> Option<&Value> {
    match value.as_array()?.as_slice() {
        [Value::String(_), entry] => Some(entry),
        _ => None,
    }
}

fn is_image_attachment(value: &Value) -> bool {
    record(Some(value)).is_some_and(|image| {
        is_string(image.get("path"))
            && is_string(image.get("name"))
            && is_string(image.get("mediaType"))
    })
}

/// A file boundary: every recorded file has a SHA-256 hex hash and permission bits.
fn is_file_boundary(value: Option<&Value>) -> bool {
    let Some(boundary) = record(value) else {
        return false;
    };
    is_boolean(boundary.get("complete"))
        && strings(boundary.get("skipped"))
        && record(boundary.get("files")).is_some_and(|files| {
            files.values().all(|file| {
                record(Some(file)).is_some_and(|file| {
                    file.get("hash")
                        .and_then(Value::as_str)
                        .is_some_and(|hash| {
                            hash.len() == 64
                                && hash
                                    .bytes()
                                    .all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9'))
                        })
                        && is_integer(file.get("mode"))
                        && number(file.get("mode"))
                            .is_some_and(|mode| (0.0..=511.0).contains(&mode))
                })
            })
        })
}

/// A streamed text block: a response segment or a plan block.
fn is_chunk_block(value: Option<&Value>) -> bool {
    record(value).is_some_and(|block| {
        is_string(block.get("id"))
            && strings(block.get("chunks"))
            && one_of(block.get("status"), &["active", "completed"])
    })
}

/// The resolved runtime configuration saved with a run.
fn is_persisted_runtime(value: Option<&Value>) -> bool {
    let Some(runtime) = record(value) else {
        return false;
    };
    is_string(runtime.get("provider"))
        && is_string(runtime.get("model"))
        && is_string(runtime.get("reasoningLevel"))
        && is_string(runtime.get("mode"))
        && is_boolean(runtime.get("planMode"))
        && record(runtime.get("policy")).is_some_and(|policy| {
            is_string(policy.get("approvalPolicy"))
                && is_string(policy.get("sandboxMode"))
                && is_boolean(policy.get("networkAccess"))
                && strings(policy.get("writableRoots"))
                && is_string(policy.get("serviceTier"))
                && is_string(policy.get("personality"))
        })
}

fn is_tool_activity(value: &Value) -> bool {
    record(Some(value)).is_some_and(|tool| {
        let summary = tool.get("summary");
        let output = tool.get("output");
        is_string(tool.get("id"))
            && is_string(tool.get("command"))
            && (matches!(summary, None | Some(Value::Null)) || is_string(summary))
            && one_of(tool.get("status"), &["running", "completed", "failed"])
            && (output.is_none() || is_string(output))
    })
}

fn is_file_activity(value: &Value) -> bool {
    record(Some(value)).is_some_and(|item| {
        is_string(item.get("path"))
            && one_of(item.get("operation"), &["created", "modified", "deleted"])
            && (item.get("diffLines").is_none()
                || every(item.get("diffLines"), |line| {
                    record(Some(line)).is_some_and(|line| {
                        one_of(line.get("kind"), &["added", "removed"])
                            && is_string(line.get("text"))
                    })
                }))
    })
}

fn is_progress_entry(value: &Value) -> bool {
    record(Some(value)).is_some_and(|item| {
        is_string(item.get("id"))
            && is_string(item.get("text"))
            && every(item.get("blocks"), |block| {
                record(Some(block))
                    .is_some_and(|block| is_string(block.get("id")) && is_string(block.get("text")))
            })
    })
}

fn is_run_event(event: &Object) -> bool {
    let segments = event.get("responseSegments");
    let stream_items = event.get("streamItems");
    is_integer(event.get("turnId"))
        && is_persisted_runtime(event.get("runtime"))
        && is_string(event.get("backendLabel"))
        && is_string(event.get("prompt"))
        && one_of(
            event.get("status"),
            &["running", "completed", "failed", "canceled"],
        )
        && every(event.get("toolActivities"), is_tool_activity)
        && every(event.get("activity"), is_file_activity)
        && every(event.get("progressEntries"), is_progress_entry)
        && (segments.is_none() || every(segments, |segment| is_chunk_block(Some(segment))))
        && (stream_items.is_none()
            || every(stream_items, |item| {
                record(Some(item)).is_some_and(|item| {
                    is_string(item.get("refId")) && is_integer(item.get("streamSeq"))
                })
            }))
        && (is_falsy(event.get("plan")) || is_chunk_block(event.get("plan")))
        && is_string(event.get("summary"))
}

fn is_persisted_event(value: &Value) -> bool {
    let Some(event) = record(Some(value)) else {
        return false;
    };
    if !is_integer(event.get("id")) || !is_number(event.get("createdAt")) {
        return false;
    }
    match event.get("type").and_then(Value::as_str) {
        Some("user") => is_string(event.get("prompt")) && is_integer(event.get("turnId")),
        Some("assistant") => {
            is_string(event.get("content"))
                && strings(event.get("contentChunks"))
                && is_integer(event.get("turnId"))
        }
        Some("system" | "error") => {
            is_string(event.get("title")) && is_string(event.get("content"))
        }
        Some("shell") => {
            is_string(event.get("command"))
                && strings(event.get("lines"))
                && strings(event.get("stderrLines"))
                && one_of(event.get("status"), &["running", "completed", "failed"])
        }
        Some("run") => is_run_event(event),
        _ => false,
    }
}

/// The draft and its cursor; the cursor must lie inside the draft, or editing after a restore
/// would go wrong.
fn is_editable_draft(draft: Option<&Value>, cursor: Option<&Value>) -> bool {
    let Some(draft) = draft.and_then(Value::as_str) else {
        return false;
    };
    is_integer(cursor)
        && number(cursor)
            .is_some_and(|cursor| cursor >= 0.0 && cursor <= js::utf16_len(draft) as f64)
}

fn has_paste_entries(value: Option<&Value>) -> bool {
    every(value, |entry| {
        registry_entry(entry).is_some_and(|texts| strings(Some(texts)))
    })
}

fn has_image_entries(value: Option<&Value>) -> bool {
    every(value, |entry| {
        registry_entry(entry).is_some_and(is_image_attachment)
    })
}

fn has_file_entries(value: Option<&Value>) -> bool {
    every(value, |entry| {
        registry_entry(entry)
            .and_then(|file| file.as_object())
            .is_some_and(|file| {
                is_string(file.get("path"))
                    && (file.get("content").is_none() || is_string(file.get("content")))
            })
    })
}

fn has_queued_prompts(value: Option<&Value>) -> bool {
    every(value, |item| {
        record(Some(item)).is_some_and(|item| {
            is_string(item.get("id"))
                && is_string(item.get("display"))
                && is_string(item.get("submitted"))
                && is_number(item.get("createdAt"))
                && every(item.get("images"), is_image_attachment)
        })
    })
}

fn has_checkpoints(value: Option<&Value>) -> bool {
    every(value, |item| {
        record(Some(item)).is_some_and(|item| {
            let invalidated = item.get("recoveryInvalidated");
            is_string(item.get("id"))
                && is_integer(item.get("turnId"))
                && is_integer(item.get("messageCount"))
                && number(item.get("messageCount")).is_some_and(|count| count >= 0.0)
                && is_string(item.get("prompt"))
                && (invalidated.is_none() || is_boolean(invalidated))
                && is_file_boundary(item.get("before"))
                && (item.get("after").is_none() || is_file_boundary(item.get("after")))
        })
    })
}

// ─── Restoring ─────────────────────────────────────────────────────────────────────────────

/// The UI state to restore. Only a question waiting for the user survives a restart; a
/// mid-run state is dropped because its run is gone.
fn restored_ui_state(value: Option<&Value>) -> Value {
    let survives = record(value).is_some_and(|state| {
        state.get("kind").and_then(Value::as_str) == Some("AWAITING_USER_ACTION")
            && is_string(state.get("question"))
            && is_integer(state.get("turnId"))
    });
    match value {
        Some(value) if survives => value.clone(),
        _ => ubume_json::json!({ "kind": "IDLE" }),
    }
}

/// The plan to restore. Only the states that wait for the user survive a restart; a plan
/// being generated or carried out lost its run, so it restarts idle.
fn restored_plan_flow(value: Option<&Value>) -> Value {
    let survives = record(value).is_some_and(|plan| {
        let kind = plan.get("kind").and_then(Value::as_str);
        let path = plan.get("planFilePath");
        matches!(kind, Some("awaiting_action" | "collecting_feedback"))
            && is_string(plan.get("currentPlan"))
            && is_string(plan.get("originalPrompt"))
            && strings(plan.get("constraints"))
            && one_of(
                plan.get("executionMode"),
                &["suggest", "auto-edit", "full-auto"],
            )
            && (matches!(path, Some(Value::Null)) || is_string(path))
            && (kind != Some("collecting_feedback")
                || one_of(plan.get("mode"), &["revise", "constraints"]))
    });
    match value {
        Some(value) if survives => value.clone(),
        _ => ubume_json::json!({ "kind": "idle" }),
    }
}

/// Why a saved snapshot was not loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkbenchRejection {
    /// A family of fields fails the checks; the reference refuses it too.
    Invalid,
    /// The snapshot passes the checks but holds a value the typed model cannot (a missing
    /// field the checks do not look at, or a value outside a field's type). The reference
    /// would load it.
    Unrepresentable(String),
}

impl WorkbenchRejection {
    /// A one-line description for diagnostics.
    pub fn message(&self) -> String {
        match self {
            WorkbenchRejection::Invalid => "invalid workbench snapshot".to_string(),
            WorkbenchRejection::Unrepresentable(reason) => {
                format!("unsupported workbench snapshot: {reason}")
            }
        }
    }
}

/// Checks an untyped saved snapshot and reads it, or says why it cannot be loaded.
///
/// Every family of fields must pass the checks. The UI state and the plan are replaced with
/// idle when they cannot survive a restart. Keys the model does not hold are kept in
/// [`WorkbenchSnapshot::unknown`].
pub fn parse_workbench_detailed(value: &Value) -> Result<WorkbenchSnapshot, WorkbenchRejection> {
    let Some(snapshot) = record(Some(value)) else {
        return Err(WorkbenchRejection::Invalid);
    };
    let field = |key: &str| snapshot.get(key);
    let valid = number(field("version")) == Some(1.0)
        && every(field("events"), is_persisted_event)
        && is_editable_draft(field("draft"), field("cursor"))
        && strings(field("history"))
        && has_paste_entries(field("pastes"))
        && has_image_entries(field("images"))
        && has_file_entries(field("files"))
        && has_queued_prompts(field("queue"))
        && has_checkpoints(field("checkpoints"))
        && (field("restoredFileBoundary").is_none()
            || is_file_boundary(field("restoredFileBoundary")));
    if !valid {
        return Err(WorkbenchRejection::Invalid);
    }

    let mut effective = snapshot.clone();
    effective.insert("uiState".into(), restored_ui_state(field("uiState")));
    effective.insert("plan".into(), restored_plan_flow(field("plan")));
    let effective = Value::Object(effective);
    let fields: Fields = serde_json::from_value(effective.clone())
        .map_err(|error| WorkbenchRejection::Unrepresentable(error.to_string()))?;
    let mut parsed = WorkbenchSnapshot {
        version: fields.version,
        events: fields.events,
        ui_state: fields.ui_state,
        plan: fields.plan,
        draft: fields.draft,
        cursor: fields.cursor,
        history: fields.history,
        pastes: fields.pastes,
        images: fields.images,
        files: fields.files,
        queue: fields.queue,
        checkpoints: fields.checkpoints,
        restored_file_boundary: fields.restored_file_boundary,
        unknown: UnknownFields::default(),
    };
    let written =
        ubume_json::to_value(&parsed.fields()).map_err(WorkbenchRejection::Unrepresentable)?;
    parsed.unknown = UnknownFields {
        root: capture(&effective, &written),
    };
    Ok(parsed)
}

/// Checks an untyped saved snapshot and reads it; `None` when it cannot be loaded.
pub fn parse_workbench(value: &Value) -> Option<WorkbenchSnapshot> {
    parse_workbench_detailed(value).ok()
}

/// Saved events made fit to show after a restart.
///
/// A conversation may have been saved mid-run, so everything still live is finished as
/// interrupted: a running run is canceled and a running shell command failed, a streaming
/// reply is committed from its pieces, and running tools, thinking blocks, response segments
/// and plan blocks are completed so nothing keeps a live cursor.
pub fn restored_events(events: &[TimelineEvent]) -> Vec<TimelineEvent> {
    events
        .iter()
        .map(|entry| match entry {
            TimelineEvent::Assistant(assistant) => {
                let mut assistant = assistant.clone();
                if !assistant.content_chunks.is_empty() {
                    assistant.content = assistant.content_chunks.concat();
                }
                assistant.content_chunks.clear();
                TimelineEvent::Assistant(assistant)
            }
            TimelineEvent::Run(run) => {
                let mut run = run.clone();
                if run.status == RunStatus::Running {
                    run.status = RunStatus::Canceled;
                    run.summary = "Interrupted before the session closed".to_string();
                }
                for tool in &mut run.tool_activities {
                    if tool.status == ToolStatus::Running {
                        tool.status = ToolStatus::Failed;
                        tool.summary = Tri::Value("Interrupted".to_string());
                    }
                }
                for progress in &mut run.progress_entries {
                    for block in &mut progress.blocks {
                        block.status = StreamStatus::Completed;
                    }
                }
                if let Some(segments) = &mut run.response_segments {
                    for segment in segments {
                        segment.status = StreamStatus::Completed;
                    }
                }
                if let Tri::Value(plan) = &mut run.plan {
                    plan.status = StreamStatus::Completed;
                }
                run.active_response_segment_id = Tri::Null;
                TimelineEvent::Run(run)
            }
            TimelineEvent::Shell(shell) if shell.status == ToolStatus::Running => {
                let mut shell = shell.clone();
                shell.status = ToolStatus::Failed;
                shell.summary = Tri::Value("Interrupted before the session closed".to_string());
                TimelineEvent::Shell(shell)
            }
            other => other.clone(),
        })
        .collect()
}

/// The events before the first event of turn `turn_id` or a later turn. Notices and shell
/// commands carry no turn, so they stay where they are in the transcript; with no such turn
/// every event is kept.
pub fn events_before_turn(events: &[TimelineEvent], turn_id: i64) -> Vec<TimelineEvent> {
    let first = events
        .iter()
        .position(|entry| entry.turn_id().is_some_and(|turn| turn >= turn_id));
    match first {
        Some(index) => events[..index].to_vec(),
        None => events.to_vec(),
    }
}
