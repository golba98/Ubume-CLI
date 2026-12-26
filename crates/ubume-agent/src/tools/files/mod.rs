//! `read`, `write`, `edit`, `str_replace_editor`, `glob` and `grep`.
//! References: `dsh-tool-fs`, `dsh-tool-str-replace-editor` and `dsh-tool-fs-search`.

mod editor;
mod glob;
mod grep;
pub mod matching;
mod mutate;
pub mod patch;
mod read;
mod search;

use std::sync::Arc;

use ubume_json::{Object, Value};

use crate::context::prompt::{Section, order};
use crate::fs::{self, FsError, FsErrorCode, FsTarget};
use crate::message::ToolSchema;
use crate::runtime::Kit;
use crate::tool::{SessionContext, Tool, ToolError};

/// What the system prompt says about these tools.
fn sections() -> Vec<Section> {
    let section = |name, order, text: &str| Section {
        name,
        order,
        text: text.to_string(),
    };
    vec![
        section(
            "tool:read",
            order::READ,
            "Use the read tool — not shell commands like cat — to inspect text files. Results \
             include line numbers. Use offset and limit to continue reading large files.",
        ),
        section(
            "tool:write",
            order::WRITE,
            "Use the write tool to create files or completely replace file contents. Existing \
             files are overwritten, so read an existing file first (the default \
             fs-observation-policy requires it) and prefer edit for targeted changes.",
        ),
        section(
            "tool:edit",
            order::EDIT,
            "Use the edit tool for targeted changes to existing UTF-8 text files. It replaces \
             literal old_string with new_string; by default old_string must appear exactly \
             once. If old_string appears multiple times, provide a more specific old_string or \
             set replace_all to true. Read the file first (the default fs-observation-policy \
             requires it), unless you just created or edited it in this session.",
        ),
        section(
            "tool:glob",
            order::GLOB,
            "Use the glob tool — not shell find — to discover files by path pattern. A pattern \
             with no \"/\" matches basenames at any depth, so \"*\" matches every file in the \
             tree rather than its top level. Results are files only, never directories, and \
             include hidden and ignored files: a result that fits comes back in \
             modification-time order, while a larger one keeps the modification-time-ordered \
             head.",
        ),
        section(
            "tool:grep",
            order::GREP,
            "Use the grep tool — not shell grep or rg — to search file contents. Use read on a \
             matched file when you need surrounding context.",
        ),
    ]
}

pub fn kit() -> Kit {
    Kit {
        tools: tools(),
        sections: sections(),
        ..Kit::default()
    }
}

/// The tools of this module.
pub fn tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(mutate::Edit::new()),
        Arc::new(glob::Glob::new()),
        Arc::new(grep::Grep::new()),
        Arc::new(read::Read::new()),
        Arc::new(editor::StrReplaceEditor::new()),
        Arc::new(mutate::Write::new()),
    ]
}

fn schema(name: &str, description: &str, parameters: Value) -> ToolSchema {
    ToolSchema {
        name: name.to_string(),
        description: description.to_string(),
        parameters: match parameters {
            Value::Object(parameters) => parameters,
            _ => Object::new(),
        },
    }
}

fn text<'a>(arguments: &'a Object, name: &str) -> Option<&'a str> {
    arguments.get(name).and_then(Value::as_str)
}

fn number(arguments: &Object, name: &str) -> Option<f64> {
    arguments.get(name).and_then(Value::as_f64)
}

/// A failure of the system is an ordinary error; the harness gives it no class.
pub(crate) fn fs_error(error: FsError) -> ToolError {
    if error.code == FsErrorCode::IoError && !error.message.starts_with("cannot ") {
        ToolError::new(error.message)
    } else {
        error.into()
    }
}

/// The folder a path starts from. With a `..` in either, links in the folder matter.
pub(crate) fn session_cwd(cwd: &str, path: &str) -> String {
    let climbs = |text: &str| text.split(['/', '\\']).any(|part| part == "..");
    if climbs(cwd) || climbs(path) {
        fs::real_path(cwd).unwrap_or_else(|_| cwd.to_string())
    } else {
        cwd.to_string()
    }
}

pub(crate) fn resolve(
    session: &SessionContext,
    cwd: &str,
    path: &str,
) -> Result<FsTarget, ToolError> {
    // The system refuses a NUL byte with words of its own; Node's are the ones to give.
    if path.contains('\0') && !ubume_text::js::trim(path).is_empty() {
        let display = session.host.flavor().resolve(cwd, &[path]);
        return Err(ToolError::new(format!(
            "The argument 'path' must be a string, Uint8Array, or URL without null bytes. \
             Received {}",
            inspect(&display)
        )));
    }
    fs::resolve(&session.host, cwd, path).map_err(fs_error)
}

/// A string as Node's errors quote one.
fn inspect(text: &str) -> String {
    let quote = ['\'', '"', '`']
        .into_iter()
        .find(|quote| !text.contains(*quote))
        .unwrap_or('\'');
    let mut out = String::from(quote);
    for scalar in text.chars() {
        match scalar {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\0'..='\u{1f}' | '\u{7f}' => out.push_str(&format!("\\x{:02X}", u32::from(scalar))),
            _ if scalar == quote => {
                out.push('\\');
                out.push(scalar);
            }
            _ => out.push(scalar),
        }
    }
    out.push(quote);
    if ubume_text::js::utf16_len(&out) > 128 {
        out = format!("{}...", ubume_text::js::slice(&out, 0, 128));
    }
    out
}

/// `text.slice(0, units)`. A character cut in two leaves its replacement, where the reference
/// keeps half of a surrogate pair.
fn head_utf16(text: &str, units: usize) -> String {
    let end = ubume_text::js::byte_index_at_utf16(text, units);
    let mut head = text[..end].to_string();
    if end < text.len() && ubume_text::js::utf16_len(&head) < units {
        head.push('\u{fffd}');
    }
    head
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_through_a_character_leaves_a_replacement() {
        assert_eq!(head_utf16("ab👍c", 3), "ab\u{fffd}");
        assert_eq!(head_utf16("ab👍c", 4), "ab👍");
        assert_eq!(head_utf16("ab", 9), "ab");
    }

    #[test]
    fn a_quoted_path_is_quoted_as_node_quotes_it() {
        assert_eq!(inspect("a\0b"), "'a\\x00b'");
        assert_eq!(inspect("it's"), "\"it's\"");
    }
}
