//! Replaces what no two runs share: folders, ports, times and random ids.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::Value;

use crate::runtime::SESSION;
use crate::support::without_launcher_note;

static ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap()
});
static PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"127\.0\.0\.1:\d+").unwrap());

/// Numbers that are times or lengths of time.
const TIMES: [&str; 5] = ["time", "createdAt", "updatedAt", "elapsedMs", "delayMs"];

/// The folders of a run and the names that stand for them.
pub struct Normal(Vec<(String, String)>);

impl Normal {
    /// `folders` are replaced in this order, so an inner folder comes before an outer one.
    pub fn new(folders: &[(&str, &str)]) -> Normal {
        Normal(
            folders
                .iter()
                .map(|(path, name)| ((*path).to_string(), (*name).to_string()))
                .collect(),
        )
    }

    pub fn apply(&self, mut recording: Value) -> Value {
        self.visit(&mut recording, &mut HashMap::new());
        recording
    }

    fn visit(&self, value: &mut Value, ids: &mut HashMap<String, String>) {
        match value {
            Value::String(text) => *text = self.text(text, ids),
            Value::Array(entries) => {
                for entry in entries {
                    self.visit(entry, ids);
                }
            }
            Value::Object(record) => {
                for (key, entry) in record.iter_mut() {
                    if TIMES.contains(&key.as_str()) && entry.is_number() {
                        *entry = 0.into();
                    } else if key == "_argsDigest" {
                        // It covers paths. The test of the event view checks the digest itself.
                        *entry = "<digest>".into();
                    } else {
                        self.visit(entry, ids);
                    }
                }
            }
            _ => {}
        }
    }

    fn text(&self, text: &str, ids: &mut HashMap<String, String>) -> String {
        let mut text = without_launcher_note(text);
        for (path, name) in &self.0 {
            text = text.replace(path, name);
        }
        let text = PORT.replace_all(&text, "127.0.0.1:<port>");
        // Random ids are numbered as they appear, so that it still shows which are the same.
        let numbered = ID.replace_all(&text, |found: &Captures| {
            let id = &found[0];
            if id == SESSION {
                return id.to_string();
            }
            let next = format!("<id {}>", ids.len() + 1);
            ids.entry(id.to_string()).or_insert(next).clone()
        });
        numbered.into_owned()
    }
}

/// Where two recordings differ, as one line for each place, up to `limit`.
pub fn differences(got: &Value, want: &Value, limit: usize) -> Vec<String> {
    let mut found = Vec::new();
    compare(got, want, "", limit, &mut found);
    found
}

fn compare(got: &Value, want: &Value, path: &str, limit: usize, found: &mut Vec<String>) {
    if found.len() >= limit || got == want {
        return;
    }
    match (got, want) {
        (Value::Object(left), Value::Object(right)) => {
            let missing = right.keys().filter(|key| !left.contains_key(*key));
            for key in left.keys().chain(missing) {
                let at = format!("{path}/{key}");
                match (left.get(key), right.get(key)) {
                    (Some(got), Some(want)) => compare(got, want, &at, limit, found),
                    (Some(got), None) => found.push(format!("{at}: only here: {}", short(got))),
                    _ => found.push(format!("{at}: missing: {}", short(&right[key]))),
                }
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            for (index, (got, want)) in left.iter().zip(right).enumerate() {
                compare(got, want, &format!("{path}/{index}"), limit, found);
            }
            if left.len() != right.len() {
                found.push(format!(
                    "{path}: {} entries, the reference has {}",
                    left.len(),
                    right.len()
                ));
            }
        }
        (Value::String(left), Value::String(right)) => {
            let same = left
                .char_indices()
                .zip(right.chars())
                .find(|((_, left), right)| left != right)
                .map_or(left.len().min(right.len()), |((index, _), _)| index);
            let part = |text: &str| text[same..].chars().take(160).collect::<String>();
            found.push(format!(
                "{path}: differs from byte {same}\n    got: {:?}\n   want: {:?}",
                part(left),
                part(right)
            ));
        }
        _ => found.push(format!(
            "{path}\n    got: {}\n   want: {}",
            short(got),
            short(want)
        )),
    }
}

fn short(value: &Value) -> String {
    value.to_string().chars().take(240).collect()
}
