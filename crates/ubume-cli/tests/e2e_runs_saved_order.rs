//! The order of keys in what a run saves, which the runs differential compares byte for byte
//! with the reference's files. These cases run without the reference.

use ubume_core::session::types::RunProgressEntry;
use ubume_json::{Value, from_str, to_value};

fn keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect()
}

/// The reference creates a progress entry as `{id, source, sequence, createdAt, updatedAt,
/// text, blocks, pendingNewlineCount}` (`appendRunThinking` in `chatLifecycle.ts`), so a saved
/// chat lists `text` after the times, not after `source`.
#[test]
fn a_progress_entry_is_saved_with_its_text_after_its_times() {
    let entry: RunProgressEntry = from_str(
        r#"{"pendingNewlineCount":0,"blocks":[],"text":"a note","updatedAt":2,"createdAt":1,"sequence":1,"source":"stderr","id":"stderr-1"}"#,
    )
    .expect("an entry");
    let value = to_value(&entry).expect("a value");
    assert_eq!(
        keys(&value),
        [
            "id",
            "source",
            "sequence",
            "createdAt",
            "updatedAt",
            "text",
            "blocks",
            "pendingNewlineCount"
        ]
    );
}
