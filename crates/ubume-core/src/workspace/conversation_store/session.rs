//! Reading the workbench snapshot saved with a conversation.
//!
//! The reference's validator checks only some keys of a saved workbench and keeps every other
//! value exactly as it was, so a snapshot written by an older version without a newer key, or
//! with an odd value in a key nobody checks, still loads there. The typed model needs those
//! keys to hold values of its types. So before it reads a snapshot, every unchecked key that
//! is missing or holds a value the model cannot take is given a placeholder, and the original
//! is remembered: a save writes the original back in place of a placeholder that is still
//! unchanged, as the reference writes such a snapshot back as it found it.

use std::collections::HashMap;

use ubume_json::Value;

use crate::session::workbench::WorkbenchSnapshot;
use crate::session::workbench_snapshot::{WorkbenchRejection, parse_workbench_detailed};

/// One step from a snapshot's root to a value: an object key, or an array element named by
/// its identity (its `id`, its placeholder, or its index, numbered when repeated).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Key(String),
    Item(String),
}

/// A key given a placeholder, or taken out, because the saved value did not fit the model.
#[derive(Debug, Clone, PartialEq)]
struct Fill {
    path: Vec<Step>,
    key: &'static str,
    /// What the key was given; `None` when it was taken out.
    placeholder: Option<Value>,
    /// What the file held; `None` when the key was missing.
    original: Option<Value>,
}

/// The keys of a saved workbench given placeholders when it was read, so the original values
/// can be written back when it is saved unchanged.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionFills {
    fills: Vec<Fill>,
}

impl SessionFills {
    /// Whether every key fitted the model as it was.
    pub fn is_empty(&self) -> bool {
        self.fills.is_empty()
    }

    /// The keys given placeholders, as `path.key` strings, for diagnostics and tests.
    pub fn describe(&self) -> Vec<String> {
        self.fills
            .iter()
            .map(|fill| {
                let mut parts: Vec<String> = fill
                    .path
                    .iter()
                    .map(|step| match step {
                        Step::Key(key) | Step::Item(key) => key.clone(),
                    })
                    .collect();
                parts.push(fill.key.to_string());
                parts.join(".")
            })
            .collect()
    }

    /// Puts the original values back into a written snapshot wherever a placeholder is still
    /// unchanged: a key that was missing is removed, an odd value is restored.
    pub fn restore(&self, written: &mut Value) {
        for fill in &self.fills {
            let Some(Value::Object(object)) = locate(written, &fill.path) else {
                continue;
            };
            let unchanged = match &fill.placeholder {
                Some(placeholder) => object
                    .get(fill.key)
                    .is_some_and(|value| same_json(value, placeholder)),
                None => !object.contains_key(fill.key),
            };
            if !unchanged {
                continue;
            }
            match &fill.original {
                Some(original) => {
                    object.insert(fill.key.to_string(), original.clone());
                }
                None => {
                    object.shift_remove(fill.key);
                }
            }
        }
    }
}

/// Whether two values are the same JSON, numbers compared by value (`0` and `0.0` agree).
fn same_json(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        _ => left == right,
    }
}

/// A saved workbench as read, with the keys that were given placeholders.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSession {
    /// The workbench.
    pub snapshot: WorkbenchSnapshot,
    /// The keys given placeholders, restored on save.
    pub fills: SessionFills,
}

/// Identities of an array's elements: `id:<id>`, `entry:<placeholder>` or `index:<n>`,
/// numbered when one repeats.
pub(crate) fn element_identities(items: &[Value]) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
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

fn locate<'a>(value: &'a mut Value, path: &[Step]) -> Option<&'a mut Value> {
    let Some((first, rest)) = path.split_first() else {
        return Some(value);
    };
    match (first, value) {
        (Step::Key(key), Value::Object(object)) => locate(object.get_mut(key)?, rest),
        (Step::Item(identity), Value::Array(items)) => {
            let position = element_identities(items)
                .iter()
                .position(|candidate| candidate == identity)?;
            locate(&mut items[position], rest)
        }
        _ => None,
    }
}

/// The values a key of the model can take.
#[derive(Debug, Clone, Copy)]
enum Kind {
    /// Any number.
    Number,
    /// A whole number from 0.
    Count,
    /// A whole number.
    Integer,
    Text,
    Flag,
    Object,
    Array,
    /// One of these strings; the first is the placeholder.
    Choice(&'static [&'static str]),
}

impl Kind {
    fn fits(self, value: &Value) -> bool {
        let whole = |value: &Value| {
            value
                .as_f64()
                .is_some_and(|number| number.is_finite() && number.fract() == 0.0)
        };
        match self {
            Kind::Number => value.is_number(),
            Kind::Count => {
                whole(value)
                    && value
                        .as_f64()
                        .is_some_and(|n| (0.0..18_446_744_073_709_551_616.0).contains(&n))
            }
            Kind::Integer => {
                whole(value)
                    && value.as_f64().is_some_and(|n| {
                        (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&n)
                    })
            }
            Kind::Text => value.is_string(),
            Kind::Flag => value.is_boolean(),
            Kind::Object => value.is_object(),
            Kind::Array => value.is_array(),
            Kind::Choice(choices) => value.as_str().is_some_and(|text| choices.contains(&text)),
        }
    }

    fn placeholder(self) -> Value {
        match self {
            Kind::Number | Kind::Count | Kind::Integer => Value::from(0),
            Kind::Text => Value::from(""),
            Kind::Flag => Value::Bool(false),
            Kind::Object => Value::Object(ubume_json::Object::new()),
            Kind::Array => Value::Array(Vec::new()),
            Kind::Choice(choices) => Value::from(choices.first().copied().unwrap_or_default()),
        }
    }
}

/// How a key of the model is held, and whether the reference checks it.
#[derive(Debug, Clone, Copy)]
enum Rule {
    /// Never checked; the model needs it present and not null.
    Required(&'static str, Kind),
    /// Never checked; the model writes it always, null when there is no value.
    Nullable(&'static str, Kind),
    /// Never checked; the model takes it absent or null.
    Optional(&'static str, Kind),
    /// Checked by the reference with the test given, which is looser than the model: a value
    /// that passes the test but does not fit the model gets the placeholder; any other value
    /// is left for the validator to refuse.
    Loose(&'static str, Kind, fn(&Value) -> bool),
    /// Checked by the reference only when the value is truthy; a falsy value other than null
    /// stands for no value and is taken out.
    Falsy(&'static str),
}

fn is_string(value: &Value) -> bool {
    value.is_string()
}

fn is_integer(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|number| number.is_finite() && number.fract() == 0.0)
}

/// JavaScript's truthiness of a JSON value.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

const MEDIA_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/gif"];
const IMAGE: &[Rule] = &[
    Rule::Loose("mediaType", Kind::Choice(MEDIA_TYPES), is_string),
    Rule::Required("bytes", Kind::Count),
];
const FILE: &[Rule] = &[Rule::Optional("hash", Kind::Text)];
const SHELL: &[Rule] = &[
    Rule::Optional("summary", Kind::Text),
    Rule::Nullable("exitCode", Kind::Integer),
    Rule::Nullable("durationMs", Kind::Number),
];
const RUN: &[Rule] = &[
    Rule::Required("startedAt", Kind::Number),
    Rule::Nullable("durationMs", Kind::Number),
    Rule::Required("backendId", Kind::Text),
    Rule::Required("truncatedOutput", Kind::Flag),
    Rule::Required("touchedFileCount", Kind::Count),
    Rule::Optional("activitySummary", Kind::Object),
    Rule::Optional("errorMessage", Kind::Text),
    Rule::Optional("lastStreamSeq", Kind::Count),
    Rule::Optional("activeResponseSegmentId", Kind::Text),
    Rule::Falsy("plan"),
    Rule::Optional("approvedPlan", Kind::Text),
    Rule::Optional("responsePresentation", Kind::Choice(&["assistant", "plan"])),
];
const RUNTIME: &[Rule] = &[
    Rule::Loose(
        "mode",
        Kind::Choice(&["suggest", "auto-edit", "full-auto"]),
        is_string,
    ),
    Rule::Optional("antigravityCommandPath", Kind::Text),
    Rule::Optional("codexCommandPath", Kind::Text),
];
const POLICY: &[Rule] = &[
    Rule::Loose(
        "approvalPolicy",
        Kind::Choice(&["on-request", "untrusted", "never"]),
        is_string,
    ),
    Rule::Loose(
        "sandboxMode",
        Kind::Choice(&["read-only", "workspace-write", "danger-full-access"]),
        is_string,
    ),
    Rule::Loose("serviceTier", Kind::Choice(&["flex", "fast"]), is_string),
    Rule::Loose(
        "personality",
        Kind::Choice(&["none", "friendly", "pragmatic"]),
        is_string,
    ),
    Rule::Required("allowExternalFileImport", Kind::Flag),
    Rule::Required("attachmentDir", Kind::Text),
];
const PROGRESS_ENTRY: &[Rule] = &[
    Rule::Required(
        "source",
        Kind::Choice(&[
            "transcript",
            "reasoning",
            "todo",
            "stdout",
            "tool",
            "activity",
            "stderr",
        ]),
    ),
    Rule::Required("sequence", Kind::Count),
    Rule::Required("createdAt", Kind::Number),
    Rule::Required("updatedAt", Kind::Number),
    Rule::Required("pendingNewlineCount", Kind::Count),
];
const PROGRESS_BLOCK: &[Rule] = &[
    Rule::Required("sequence", Kind::Count),
    Rule::Required("createdAt", Kind::Number),
    Rule::Required("updatedAt", Kind::Number),
    Rule::Required("status", Kind::Choice(&["completed", "active"])),
    Rule::Optional("streamSeq", Kind::Count),
];
const TOOL: &[Rule] = &[
    Rule::Optional(
        "authorization",
        Kind::Choice(&[
            "requested",
            "pending",
            "approved",
            "denied",
            "cancelled",
            "executing",
        ]),
    ),
    Rule::Required("startedAt", Kind::Number),
    Rule::Optional("completedAt", Kind::Number),
    Rule::Optional("outputTruncated", Kind::Flag),
    Rule::Optional("streamSeq", Kind::Count),
];
const FILE_ACTIVITY: &[Rule] = &[
    Rule::Required("detectedAt", Kind::Number),
    Rule::Optional("addedLines", Kind::Count),
    Rule::Optional("removedLines", Kind::Count),
];
const SUMMARY: &[Rule] = &[
    Rule::Required("created", Kind::Count),
    Rule::Required("modified", Kind::Count),
    Rule::Required("deleted", Kind::Count),
    Rule::Required("totalActivityCount", Kind::Count),
    Rule::Required("recent", Kind::Array),
];
const RECENT: &[Rule] = &[
    Rule::Required("path", Kind::Text),
    Rule::Required(
        "operation",
        Kind::Choice(&["modified", "created", "deleted"]),
    ),
    Rule::Required("detectedAt", Kind::Number),
    Rule::Optional("addedLines", Kind::Count),
    Rule::Optional("removedLines", Kind::Count),
    Rule::Optional("diffLines", Kind::Array),
];
const DIFF_LINE: &[Rule] = &[
    Rule::Required("kind", Kind::Choice(&["added", "removed"])),
    Rule::Required("text", Kind::Text),
];
const STREAM_ITEM: &[Rule] = &[
    Rule::Required(
        "kind",
        Kind::Choice(&["action", "thinking", "response", "plan"]),
    ),
    Rule::Loose("streamSeq", Kind::Count, is_integer),
];
const STREAM_BLOCK: &[Rule] = &[
    Rule::Required("streamSeq", Kind::Count),
    Rule::Required("startedAt", Kind::Number),
];

/// Gives placeholders to the keys of objects found while walking.
struct Filler {
    fills: Vec<Fill>,
}

fn child_path(path: &[Step], key: &str) -> Vec<Step> {
    let mut path = path.to_vec();
    path.push(Step::Key(key.to_string()));
    path
}

impl Filler {
    fn apply(&mut self, value: &mut Value, path: &[Step], rules: &[Rule]) {
        let Value::Object(object) = value else {
            return;
        };
        for rule in rules {
            let (key, kind) = match *rule {
                Rule::Required(key, kind)
                | Rule::Nullable(key, kind)
                | Rule::Optional(key, kind)
                | Rule::Loose(key, kind, _) => (key, kind),
                Rule::Falsy(key) => (key, Kind::Object),
            };
            let current = object.get(key);
            let fits = current.is_some_and(|value| kind.fits(value));
            let (placeholder, original) = match (*rule, current) {
                (Rule::Falsy(_), Some(value)) if !value.is_null() && !is_truthy(value) => {
                    (None, Some(value.clone()))
                }
                (Rule::Falsy(_), _) => continue,
                (_, Some(_)) if fits => continue,
                (Rule::Loose(_, _, test), Some(value)) if test(value) => {
                    (Some(kind.placeholder()), Some(value.clone()))
                }
                (Rule::Loose(..), _) => continue,
                (Rule::Required(..), current) => (Some(kind.placeholder()), current.cloned()),
                (Rule::Nullable(..), Some(Value::Null)) => continue,
                (Rule::Nullable(..), current) => (Some(Value::Null), current.cloned()),
                (Rule::Optional(..), None | Some(Value::Null)) => continue,
                (Rule::Optional(..), Some(value)) => (None, Some(value.clone())),
            };
            match &placeholder {
                Some(placeholder) => {
                    object.insert(key.to_string(), placeholder.clone());
                }
                None => {
                    object.shift_remove(key);
                }
            }
            self.fills.push(Fill {
                path: path.to_vec(),
                key,
                placeholder,
                original,
            });
        }
    }

    /// Calls `each` with every element of the array at `key` of `value` and its path.
    fn items(
        value: &mut Value,
        path: &[Step],
        key: &str,
        mut each: impl FnMut(&mut Value, Vec<Step>),
    ) {
        let Some(Value::Array(items)) =
            value.as_object_mut().and_then(|object| object.get_mut(key))
        else {
            return;
        };
        let identities = element_identities(items);
        for (identity, item) in identities.into_iter().zip(items.iter_mut()) {
            let mut item_path = child_path(path, key);
            item_path.push(Step::Item(identity));
            each(item, item_path);
        }
    }

    /// Applies `rules` to every element of the array at `key`.
    fn each(&mut self, value: &mut Value, path: &[Step], key: &str, rules: &[Rule]) {
        Filler::items(value, path, key, |item, item_path| {
            self.apply(item, &item_path, rules);
        });
    }

    fn child<'a>(
        value: &'a mut Value,
        path: &[Step],
        key: &str,
    ) -> Option<(&'a mut Value, Vec<Step>)> {
        let child = value.as_object_mut()?.get_mut(key)?;
        Some((child, child_path(path, key)))
    }

    fn run(&mut self, event: &mut Value, path: &[Step]) {
        self.apply(event, path, RUN);
        if let Some((runtime, runtime_path)) = Filler::child(event, path, "runtime") {
            self.apply(runtime, &runtime_path, RUNTIME);
            if let Some((policy, policy_path)) = Filler::child(runtime, &runtime_path, "policy") {
                self.apply(policy, &policy_path, POLICY);
            }
        }
        Filler::items(event, path, "progressEntries", |entry, entry_path| {
            self.apply(entry, &entry_path, PROGRESS_ENTRY);
            self.each(entry, &entry_path, "blocks", PROGRESS_BLOCK);
        });
        self.each(event, path, "toolActivities", TOOL);
        self.each(event, path, "activity", FILE_ACTIVITY);
        if let Some((summary, summary_path)) = Filler::child(event, path, "activitySummary") {
            self.apply(summary, &summary_path, SUMMARY);
            Filler::items(summary, &summary_path, "recent", |item, item_path| {
                self.apply(item, &item_path, RECENT);
                self.each(item, &item_path, "diffLines", DIFF_LINE);
            });
        }
        self.each(event, path, "streamItems", STREAM_ITEM);
        self.each(event, path, "responseSegments", STREAM_BLOCK);
        if let Some((plan, plan_path)) = Filler::child(event, path, "plan") {
            self.apply(plan, &plan_path, STREAM_BLOCK);
        }
    }

    /// The second element of every `[placeholder, value]` entry of the array at `key`.
    fn entries(&mut self, value: &mut Value, key: &str, rules: &[Rule]) {
        Filler::items(value, &[], key, |entry, entry_path| {
            if let Value::Array(pair) = entry
                && let Some(item) = pair.get_mut(1)
            {
                let mut item_path = entry_path;
                item_path.push(Step::Item("index:1#1".to_string()));
                self.apply(item, &item_path, rules);
            }
        });
    }

    fn snapshot(&mut self, value: &mut Value) {
        Filler::items(value, &[], "events", |event, event_path| {
            match event.get("type").and_then(Value::as_str) {
                Some("run") => self.run(event, &event_path),
                Some("shell") => self.apply(event, &event_path, SHELL),
                _ => {}
            }
        });
        self.entries(value, "images", IMAGE);
        self.entries(value, "files", FILE);
        Filler::items(value, &[], "queue", |item, item_path| {
            self.each(item, &item_path, "images", IMAGE);
        });
    }
}

/// Reads the saved workbench of a conversation. Keys the reference's validator never checks
/// are given placeholders when they are missing or hold values the model cannot take, as
/// described above. A snapshot the reference would refuse, or one the typed model still
/// cannot hold, is refused; the caller then restores the dialogue alone.
pub fn parse_session(value: &Value) -> Result<ParsedSession, WorkbenchRejection> {
    let mut filled = value.clone();
    let mut filler = Filler { fills: Vec::new() };
    if filled.is_object() {
        filler.snapshot(&mut filled);
    }
    let snapshot = parse_workbench_detailed(&filled)?;
    Ok(ParsedSession {
        snapshot,
        fills: SessionFills {
            fills: filler.fills,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_follow_ids_placeholders_and_positions() {
        let items: Vec<Value> = vec![
            ubume_json::json!({ "id": 1 }),
            ubume_json::json!({ "id": 1 }),
            ubume_json::json!(["[Image 1]", {}]),
            ubume_json::json!(3),
        ];
        assert_eq!(
            element_identities(&items),
            ["id:1#1", "id:1#2", "entry:\"[Image 1]\"#1", "index:3#1"]
        );
    }

    #[test]
    fn originals_come_back_only_where_placeholders_are_unchanged() {
        let mut value = ubume_json::json!({
            "events": [{
                "id": 7,
                "type": "run",
                "runtime": { "mode": "yolo", "policy": {} },
                "streamItems": [{ "kind": {}, "streamSeq": 1, "refId": "r" }],
                "lastStreamSeq": -1,
            }],
            "images": [["[Image 1]", { "path": "p" }]],
        });
        let original = value.clone();
        let mut filler = Filler { fills: Vec::new() };
        filler.snapshot(&mut value);
        let fills = SessionFills {
            fills: filler.fills,
        };
        let described = fills.describe();
        for expected in [
            "events.id:7#1.backendId",
            "events.id:7#1.runtime.mode",
            "events.id:7#1.streamItems.index:0#1.kind",
            "events.id:7#1.lastStreamSeq",
            "images.entry:\"[Image 1]\"#1.index:1#1.bytes",
        ] {
            assert!(described.contains(&expected.to_string()), "{described:?}");
        }
        assert_eq!(value["events"][0]["runtime"]["mode"], "suggest");
        assert!(value["events"][0].get("lastStreamSeq").is_none());
        let mut unchanged = value.clone();
        fills.restore(&mut unchanged);
        assert_eq!(unchanged["events"][0]["runtime"]["mode"], "yolo");
        assert_eq!(
            unchanged["events"][0]["streamItems"][0]["kind"],
            original["events"][0]["streamItems"][0]["kind"]
        );
        assert_eq!(unchanged["events"][0]["lastStreamSeq"], -1);
        assert!(unchanged["events"][0].get("startedAt").is_none());
        assert!(unchanged["images"][0][1].get("bytes").is_none());
        value["events"][0]["backendId"] = Value::from("codex");
        value["events"][0]["lastStreamSeq"] = Value::from(4);
        fills.restore(&mut value);
        assert_eq!(value["events"][0]["backendId"], "codex");
        assert_eq!(value["events"][0]["lastStreamSeq"], 4);
    }
}
