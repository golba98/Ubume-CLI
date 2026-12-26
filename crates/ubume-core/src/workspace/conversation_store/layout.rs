//! The key order of a written workbench snapshot.
//!
//! The reference writes a snapshot with the key order of its objects in memory: a snapshot it
//! loaded keeps the order of the file it came from, and an event it created has the order of
//! the code that built it. The typed model writes keys in a fixed order, so before a snapshot
//! is written its objects are put back in the order the reference would have: an object that
//! was loaded takes the order it had in the file (keys added since go last), and an event that
//! was not loaded takes the order of the reference's main constructor for its kind.

use ubume_json::{Object, Value};

use super::session::element_identities;

/// The key order of each kind of event as the reference's main constructor for it builds it.
/// Keys not named keep their place after these.
fn construction_order(kind: &str) -> &'static [&'static str] {
    match kind {
        "user" => &["id", "type", "createdAt", "prompt", "turnId"],
        "assistant" => &[
            "id",
            "type",
            "createdAt",
            "content",
            "contentChunks",
            "turnId",
        ],
        "system" | "error" => &["id", "type", "createdAt", "title", "content"],
        "shell" => &[
            "id",
            "createdAt",
            "type",
            "command",
            "lines",
            "stderrLines",
            "summary",
            "status",
            "exitCode",
            "durationMs",
        ],
        "run" => &[
            "id",
            "type",
            "createdAt",
            "startedAt",
            "durationMs",
            "backendId",
            "backendLabel",
            "runtime",
            "prompt",
            "progressEntries",
            "status",
            "summary",
            "truncatedOutput",
            "toolActivities",
            "activity",
            "touchedFileCount",
            "errorMessage",
            "turnId",
            "streamItems",
            "responseSegments",
            "lastStreamSeq",
            "activeResponseSegmentId",
            "plan",
            "approvedPlan",
            "responsePresentation",
        ],
        _ => &[],
    }
}

/// Rebuilds `object` with the keys named in `order` first, in that order, then the rest in
/// their present order.
fn ordered<'a>(object: &mut Object, order: impl Iterator<Item = &'a str>) {
    let mut rebuilt = Object::new();
    for key in order {
        if let Some((key, value)) = object.shift_remove_entry(key) {
            rebuilt.insert(key, value);
        }
    }
    rebuilt.extend(std::mem::take(object));
    *object = rebuilt;
}

/// Puts the keys of `written`, at every depth, in the order of the matching objects in
/// `original`. Array elements are matched by identity, as unknown keys are.
fn like(written: &mut Value, original: &Value) {
    match (written, original) {
        (Value::Object(written), Value::Object(original)) => {
            ordered(written, original.keys().map(String::as_str));
            for (key, value) in written.iter_mut() {
                if let Some(original) = original.get(key) {
                    like(value, original);
                }
            }
        }
        (Value::Array(written), Value::Array(original)) => {
            let originals: Vec<(String, &Value)> = element_identities(original)
                .into_iter()
                .zip(original.iter())
                .collect();
            let identities = element_identities(written);
            for (identity, item) in identities.iter().zip(written.iter_mut()) {
                if let Some((_, original)) = originals.iter().find(|(name, _)| name == identity) {
                    like(item, original);
                }
            }
        }
        _ => {}
    }
}

/// Gives every event of `written` that has no counterpart in `original` the key order of the
/// reference's constructor for its kind.
fn order_new_events(written: &mut Value, original: Option<&Value>) {
    let known: Vec<String> = original
        .and_then(|original| original.get("events"))
        .and_then(Value::as_array)
        .map(|events| element_identities(events))
        .unwrap_or_default();
    let Some(Value::Array(events)) = written.get_mut("events") else {
        return;
    };
    let identities = element_identities(events);
    for (identity, event) in identities.iter().zip(events.iter_mut()) {
        if known.contains(identity) {
            continue;
        }
        if let Value::Object(object) = event {
            let kind = object
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            ordered(object, construction_order(&kind).iter().copied());
        }
    }
}

/// Puts a written snapshot's keys in the order the reference would write them, given the
/// snapshot as it was read from the file, when it was.
pub(crate) fn reference_layout(written: &mut Value, original: Option<&Value>) {
    order_new_events(written, original);
    if let Some(original) = original {
        like(written, original);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(value: &Value) -> Vec<&str> {
        value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect()
    }

    #[test]
    fn loaded_objects_keep_their_order_and_new_events_follow_their_constructor() {
        let original = ubume_json::json!({
            "events": [{ "createdAt": 1, "id": 4, "type": "system", "title": "t", "content": "c" }],
            "version": 1,
        });
        let mut written = ubume_json::json!({
            "version": 1,
            "events": [
                { "type": "system", "id": 4, "createdAt": 1, "title": "t", "content": "c" },
                { "type": "shell", "id": 5, "createdAt": 2, "command": "ls", "lines": [] },
            ],
            "draft": "",
        });
        reference_layout(&mut written, Some(&original));
        assert_eq!(keys(&written), ["events", "version", "draft"]);
        assert_eq!(
            keys(&written["events"][0]),
            ["createdAt", "id", "type", "title", "content"]
        );
        assert_eq!(
            keys(&written["events"][1]),
            ["id", "createdAt", "type", "command", "lines"]
        );
    }
}
