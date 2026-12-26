//! What the model is told about the skills, and what a `/name` in a message asks for.
//! Reference: `dsh-tool-skill`.

use std::sync::LazyLock;

use regex::Regex;
use ubume_json::{Object, Value, json};

use crate::message::{ContentBlock, Message, MessageSource, Role};
use crate::session::SessionLog;

/// The kind of source a catalog message has.
const KIND: &str = "skill-catalog";
/// The longest description the catalog carries, in UTF-16 units.
const MAX_DESCRIPTION: usize = 500;

/// One line of the catalog: a skill's name and description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub name: String,
    pub description: String,
}

/// The entry of a skill: its description on one line, cut when too long.
pub fn entry(name: &str, description: &str) -> CatalogEntry {
    static SPACE: LazyLock<Regex> = LazyLock::new(|| {
        // What `\s` matches in JavaScript.
        Regex::new(r"[\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]+")
            .expect("the pattern is written in this program")
    });
    let line = SPACE.replace_all(description, " ");
    let line = ubume_text::js::trim(&line);
    let description = if ubume_text::js::utf16_len(line) <= MAX_DESCRIPTION {
        line.to_string()
    } else {
        let start = ubume_text::js::slice(line, 0, MAX_DESCRIPTION as i64 - 3);
        format!("{start}...")
    };
    CatalogEntry {
        name: name.to_string(),
        description,
    }
}

/// The message that lists the skills; `update` when an earlier one is to be replaced.
pub fn message(entries: &[CatalogEntry], update: bool) -> Message {
    const DIRECT: &str = "A user may also invoke a skill directly; its <skill_content> block then \
        appears in this conversation. Follow it, and do not call the `skill` tool again for that \
        skill.";
    let mut lines = vec!["<system-reminder>".to_string()];
    let intro = if update {
        "The available skill catalog changed. This complete catalog replaces every earlier \
         available-skills list in this session:"
    } else {
        "A skill is a reusable set of task-specific instructions. The following skills are \
         available in this session:"
    };
    lines.extend([intro, "", "<available_skills>"].map(str::to_string));
    lines.extend(entries.iter().map(|entry| {
        let description = escape_text(&entry.description);
        format!("- `{}`: {description}", entry.name)
    }));
    lines.extend(["</available_skills>", ""].map(str::to_string));
    let closing: &[&str] = if !update {
        &[
            "If the user names a skill, or the task clearly matches a skill's description, call \
             the `skill` tool with the exact skill name before taking task actions. Load all \
             applicable skills, then follow their full instructions. This catalog contains \
             summaries only; do not infer or follow a skill's instructions until it has been \
             loaded.",
            DIRECT,
        ]
    } else if entries.is_empty() {
        &[
            "No skills are currently available through the `skill` tool. Do not use names from \
             earlier skill catalogs.",
            "A user may still invoke a skill directly; its <skill_content> block then appears in \
             this conversation. Follow it, and do not call the `skill` tool for it.",
        ]
    } else {
        &[
            "Use only names in this replacement catalog. If the user names a listed skill, or \
             the task clearly matches its description, call the `skill` tool with the exact name \
             before acting.",
            DIRECT,
        ]
    };
    lines.extend(closing.iter().map(|line| line.to_string()));
    lines.push("</system-reminder>".to_string());

    let mut source = Object::new();
    source.insert("kind".into(), KIND.into());
    source.insert("form".into(), "catalog".into());
    if update {
        source.insert("update".into(), true.into());
    }
    let listed = entries
        .iter()
        .map(|entry| json!({ "name": entry.name, "description": entry.description }));
    source.insert("entries".into(), Value::Array(listed.collect()));
    Message::new(
        Role::User,
        vec![ContentBlock::text(lines.join("\n"))],
        MessageSource::Other(source),
    )
}

/// The entries a source of a catalog message records; None when it is not one that can be read.
pub fn entries_of(source: &Value) -> Option<Vec<CatalogEntry>> {
    if source.get("kind")?.as_str()? != KIND {
        return None;
    }
    let listed = source.get("entries")?.as_array()?;
    let read = |entry: &Value| {
        let name = entry
            .get("name")?
            .as_str()
            .filter(|name| !name.is_empty())?;
        let description = entry.get("description")?.as_str()?;
        Some(CatalogEntry {
            name: name.to_string(),
            description: description.to_string(),
        })
    };
    listed.iter().map(read).collect()
}

/// What the session has been told: whether any catalog, and the entries of the newest one the
/// model still sees.
pub fn told(log: &SessionLog) -> (bool, Option<Vec<CatalogEntry>>) {
    let mut published = false;
    for event in log.events().iter().rev() {
        if event.kind != "user/message" {
            continue;
        }
        let Some(entries) = event.data.get("source").and_then(entries_of) else {
            continue;
        };
        published = true;
        if log.nodes().contains(&event.seq) {
            return (true, Some(entries));
        }
    }
    (published, None)
}

/// The names asked for with `/name` in what the person wrote, in the order they first come.
pub fn invoked_names(messages: &[Message]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for message in messages {
        if message.source != MessageSource::User {
            continue;
        }
        for block in &message.content {
            let ContentBlock::Text { text } = block else {
                continue;
            };
            // A name stands between spaces, so that paths and fractions are not taken for one.
            let spaced = |c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}');
            for word in text.split(spaced) {
                let name = word
                    .strip_prefix('/')
                    .filter(|name| super::is_skill_name(name));
                if let Some(name) = name
                    && !names.iter().any(|seen| seen == name)
                {
                    names.push(name.to_string());
                }
            }
        }
    }
    names
}

/// Text inside the markup of a skill, so that it cannot open or close a tag.
pub fn escape_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
