//! Loading goldens and reporting how a port compares with them.

use std::fmt::Debug;

use serde::de::DeserializeOwned;

/// Reads `golden/<package>/<name>` as JSON.
pub fn load_golden<T: DeserializeOwned>(package: &str, name: &str) -> T {
    let path = crate::golden_dir(package).join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Collects mismatches so one run shows the whole picture, then fails with a sample.
#[derive(Default)]
pub struct Report {
    checked: usize,
    failures: Vec<String>,
}

impl Report {
    /// Compares one value. `what` describes the case and is only called on a mismatch.
    pub fn check<T: PartialEq + Debug>(&mut self, what: impl FnOnce() -> String, got: T, want: T) {
        self.checked += 1;
        if got != want && self.failures.len() < 400 {
            self.failures
                .push(format!("{}\n   got: {got:?}\n  want: {want:?}", what()));
        }
    }

    /// How many comparisons ran so far.
    pub fn checked(&self) -> usize {
        self.checked
    }

    /// Panics with up to 25 mismatches, or prints how many checks matched.
    pub fn finish(self, name: &str) {
        assert!(
            self.failures.is_empty(),
            "{name}: {} of {} checks differ from the reference (showing up to 25)\n{}",
            self.failures.len(),
            self.checked,
            self.failures
                .iter()
                .take(25)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(self.checked > 0, "{name}: no checks ran");
        println!("{name}: {} checks match the reference", self.checked);
    }
}

/// Diagnostics grouped by the conversation they name, those of one conversation in the order
/// they were made. Both apps go through a folder of conversations in the order the disk gives,
/// which differs from one disk to the next, so the order between conversations means nothing.
pub fn by_conversation(mut diagnostics: Vec<String>) -> Vec<String> {
    diagnostics.sort_by_key(|message| {
        let id = message.find("chat_").map(|at| &message[at..]);
        let end = |id: &str| {
            id.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .unwrap_or(id.len())
        };
        id.map(|id| id[..end(id)].to_string())
    });
    diagnostics
}

#[cfg(test)]
mod tests {
    use super::by_conversation;

    #[test]
    fn diagnostics_are_grouped_by_conversation_and_keep_their_order_within_one() {
        let of = |messages: &[&str]| messages.iter().map(|m| m.to_string()).collect::<Vec<_>>();
        assert_eq!(
            by_conversation(of(&[
                "Skipped conversation chat_b: second",
                "Conversation chat_a: z first",
                "Skipped conversation chat_a: a then",
                "Unable to list conversations: x",
            ])),
            of(&[
                "Unable to list conversations: x",
                "Conversation chat_a: z first",
                "Skipped conversation chat_a: a then",
                "Skipped conversation chat_b: second",
            ])
        );
    }
}
