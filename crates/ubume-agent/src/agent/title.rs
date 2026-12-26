//! A session's title: the first words of what the person wrote first. References:
//! `dsh-session-title` `normalize.ts` and `ensureFallback`; Ubume turns off the plugin that
//! asks the model for a better one.

use std::sync::LazyLock;

use regex::Regex;
use ubume_json::{Value, json};

use crate::event::{Event, NewEvent};
use crate::session::{LiveSession, SessionError, SessionLog};

const MAX_WORDS: usize = 5;
const MAX_BYTES: usize = 40;

/// Terminal sequences and characters that cannot be seen, in the order they are taken out.
static INVISIBLE: LazyLock<[Regex; 5]> = LazyLock::new(|| {
    [
        r"(?s)(?:\x1B\]|\x{9D}).*?(?:\x07|\x1B\\|\z)",
        r"(?:\x1B\[|\x{9B})[0-?]*[ -/]*[@-~]",
        r"\x1B[@-_]",
        r"[\x00-\x08\x0B\x0C\x0E-\x1F\x7F-\x{9F}]",
        r"[\x{200B}\x{200E}\x{200F}\x{202A}-\x{202E}\x{2060}-\x{2064}\x{2066}-\x{206F}\x{FEFF}]",
    ]
    .map(|pattern| Regex::new(pattern).expect("a valid pattern"))
});

/// The words of `text` that can be seen.
fn words(text: &str) -> Vec<String> {
    let mut text = text.to_string();
    for pattern in INVISIBLE.iter() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    let words = text.split(ubume_text::js::is_whitespace);
    let words = words.filter(|word| !word.is_empty());
    words.map(str::to_string).collect()
}

/// The first five words of `text`, in at most 40 bytes.
fn title(text: &str) -> String {
    let mut words = words(text);
    words.truncate(MAX_WORDS);
    let mut title = words.join(" ");
    if title.len() > MAX_BYTES {
        let mut end = MAX_BYTES;
        while !title.is_char_boundary(end) {
            end -= 1;
        }
        title.truncate(end);
    }
    title
        .trim_end_matches(ubume_text::js::is_whitespace)
        .to_string()
}

/// The text of a message the person wrote.
fn written(event: &Event) -> Option<String> {
    if event.kind != "user/message" || event.data["source"]["kind"] != "user" {
        return None;
    }
    let blocks = event.data["content"].as_array()?.iter();
    let texts: Vec<&str> = blocks
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    let text = texts.join("\n");
    (!words(&text).is_empty()).then_some(text)
}

fn missing(log: &SessionLog) -> Option<Value> {
    let events = log.events();
    if events.iter().any(|event| event.kind == "session/title") {
        return None;
    }
    let mut messages = events
        .iter()
        .filter_map(|event| Some((event.seq, written(event)?)));
    let (seq, text) = messages.next()?;
    let title = title(&text);
    let source = json!({ "kind": "fallback" });
    (!title.is_empty()).then(|| json!({ "title": title, "messageSeqs": [seq], "source": source }))
}

/// Gives the session its title once the person has written something.
pub fn ensure(session: &LiveSession) -> Result<(), SessionError> {
    if let Some(data) = session.with_log(missing) {
        session.append(NewEvent::new("session/title", data))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::title;

    #[test]
    fn a_title_is_a_few_visible_words() {
        for (text, wanted) in [
            ("Read the big file", "Read the big file"),
            (
                "  one\n two\tthree four five six ",
                "one two three four five",
            ),
            ("\x1b]0;evil\x07\x1b[31mred\x1b[0m \x1bMup", "red up"),
            ("\x1b]8;;never closed", ""),
            ("\u{202e}\u{200b}\0", ""),
            ("a\u{200d}b \u{feff}c", "a\u{200d}b c"),
            ("ééééééééééééééééééééé x", "éééééééééééééééééééé"),
            (
                "0123456789 0123456789 0123456789 012345 789",
                "0123456789 0123456789 0123456789 012345",
            ),
        ] {
            assert_eq!(title(text), wanted, "{text:?}");
        }
    }
}
