//! `str_replace_editor`. Reference: `dsh-tool-str-replace-editor`. It is held by the same
//! sandbox and observation rules as `write` and `edit`, but cannot ask for more access.

use ubume_core::session::tool_details::ToolChange;
use ubume_json::{Object, Value, json};
use ubume_text::js;

use super::{fs_error, head_utf16, resolve, schema, text};
use crate::fs::{FsError, FsErrorCode, FsTarget, FsVersion, Observation, WriteIntent, local};
use crate::message::ToolSchema;
use crate::sandbox::denial_marker;
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

const MAX_OUTPUT_CHARS: usize = 16_000;
const CLIPPED: &str = "<response clipped><NOTE>To save on context only part of this file has been \
    shown to you. You should retry this tool after you have searched inside the file with \
    `grep -n` in order to find the line numbers of what you are looking for.</NOTE>";
const DESCRIPTION: &str = "\
Custom editing tool for viewing, creating and editing files
* State is persistent across command calls and discussions with the user
* If `path` is a file, `view` displays the result of applying `cat -n`. If `path` is a directory, `view` lists non-hidden files and directories up to 2 levels deep
* The `create` command cannot be used if the specified `path` already exists as a file
* If a `command` generates a long output, it will be truncated and marked with `<response clipped>`
* A null placeholder for a parameter unused by the selected command is treated as omitted. Required parameters still need values; omit `str_replace.new_str` rather than setting it to null when deleting a match

Notes for using the `str_replace` command:
* The `old_str` parameter should match EXACTLY one or more consecutive lines from the original file. Be mindful of whitespaces!
* If the `old_str` parameter is not unique in the file, the replacement will not be performed. Make sure to include enough context in `old_str` to make it unique
* The `new_str` parameter should contain the edited lines that should replace the `old_str`";

pub(super) struct StrReplaceEditor(ToolSchema);

/// A parameter that a null placeholder may stand in for.
fn optional(kind: Value, description: &str) -> Value {
    json!({ "oneOf": [kind, { "type": "null" }], "description": description })
}

impl StrReplaceEditor {
    pub(super) fn new() -> StrReplaceEditor {
        let string = || json!({ "type": "string" });
        StrReplaceEditor(schema(
            "str_replace_editor",
            DESCRIPTION,
            json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "The commands to run. Allowed options are: `view`, \
                            `create`, `str_replace`, `insert`.",
                        "enum": ["view", "create", "str_replace", "insert"]
                    },
                    "path": {
                        "type": "string",
                        "description": "Absolute path to file or directory, e.g. `/repo/file.py` \
                            or `/repo`."
                    },
                    "file_text": optional(string(), "Required string parameter of `create` \
                        command, with the content of the file to be created. A null placeholder \
                        is treated as omitted by commands that do not use this parameter."),
                    "insert_line": optional(json!({ "type": "integer" }), "Required integer \
                        parameter of `insert` command. The `new_str` will be inserted AFTER the \
                        line `insert_line` of `path`. A null placeholder is treated as omitted by \
                        commands that do not use this parameter."),
                    "new_str": optional(string(), "Optional string parameter of `str_replace` \
                        command containing the new string (if omitted, no string will be added). \
                        Required string parameter of `insert` command containing the string to \
                        insert. A null placeholder is accepted only by commands that do not use \
                        this parameter."),
                    "old_str": optional(string(), "Required string parameter of `str_replace` \
                        command containing the string in `path` to replace. A null placeholder is \
                        treated as omitted by commands that do not use this parameter."),
                    "view_range": optional(
                        json!({ "type": "array", "items": { "type": "integer" } }),
                        "Optional parameter of `view` command when `path` points to a file. If \
                        omitted or null, the full file is shown. If provided, the file will be \
                        shown in the indicated line number range, e.g. [11, 12] will show lines \
                        11 and 12. Indexing at 1 to start. Setting `[start_line, -1]` shows all \
                        lines from `start_line` to the end of the file."),
                },
                "required": ["command", "path"]
            }),
        ))
    }
}

fn clip(content: String) -> String {
    if js::utf16_len(&content) <= MAX_OUTPUT_CHARS {
        content
    } else {
        head_utf16(&content, MAX_OUTPUT_CHARS) + CLIPPED
    }
}

fn required<'a>(arguments: &'a Object, name: &str, command: &str) -> Result<&'a str, ToolError> {
    text(arguments, name).ok_or_else(|| {
        ToolError::new(format!(
            "Parameter `{name}` is required for command: {command}"
        ))
    })
}

fn target(call: &ToolCall<'_>, path: &str) -> Result<FsTarget, ToolError> {
    if js::trim(path).is_empty() {
        return Err(ToolError::new("path must be a non-empty string"));
    }
    let session = call.session;
    if !session.host.flavor().is_absolute(path) {
        return Err(ToolError::new(format!(
            "The path {path} is not an absolute path, it should start with `/`. Maybe you meant \
             /{path}?"
        )));
    }
    resolve(session, &session.cwd, path)
}

/// What is at `target`, which `command` needs to be there.
fn existing(
    call: &ToolCall<'_>,
    target: &FsTarget,
    command: &str,
) -> Result<local::Probe, ToolError> {
    let path = &target.display_path;
    let Some(found) = local::probe(&target.key).map_err(fs_error)? else {
        call.session
            .observations
            .observe(target, Observation::Absent);
        return Err(FsError::new(
            FsErrorCode::NotFound,
            format!("The path {path} does not exist. Please provide a valid path."),
        )
        .into());
    };
    if found.is_dir && command != "view" {
        return Err(FsError::new(
            FsErrorCode::NotRegularFile,
            format!(
                "The path {path} is a directory and only the `view` command can be used on \
                 directories"
            ),
        )
        .into());
    }
    Ok(found)
}

/// Writes under the session's own policy and remembers what was written.
fn save(
    call: &ToolCall<'_>,
    target: &FsTarget,
    content: &str,
    intent: &WriteIntent,
) -> Result<(), ToolError> {
    let session = call.session;
    let written = local::write_file(
        &session.host,
        target,
        content,
        intent,
        &session.policy,
        call.cancel,
    )
    .map_err(|mut error| {
        if error.code == FsErrorCode::SandboxDenied {
            error.message = denial_marker(session.policy.mode);
        }
        fs_error(error)
    })?;
    session
        .observations
        .observe(target, Observation::Present(written.version));
    Ok(())
}

fn view(call: &ToolCall<'_>, path: &str, range: Option<&[Value]>) -> Result<String, ToolError> {
    let target = target(call, path)?;
    let found = existing(call, &target, "view")?;
    let shown = &target.display_path;
    if found.is_dir {
        if range.is_some() {
            return Err(ToolError::new(
                "The `view_range` parameter is not allowed when `path` points to a directory.",
            ));
        }
        return list(call, &target);
    }
    if !found.is_file {
        return Err(FsError::new(
            FsErrorCode::NotRegularFile,
            format!("cannot view \"{shown}\": not a regular file or directory"),
        )
        .into());
    }
    let content = local::read_text(&target).map_err(fs_error)?;
    let version: FsVersion = found.version;
    call.session
        .observations
        .observe(&target, Observation::Present(version));
    show(shown, &content, range).map(clip)
}

/// The numbered lines of a file, or of the range asked for.
fn show(path: &str, content: &str, range: Option<&[Value]>) -> Result<String, ToolError> {
    let all: Vec<&str> = content.split('\n').collect();
    let count = all.len() as f64;
    let mut header = format!(
        "Here's the content of {path} with line numbers (which has a total of {} lines)",
        all.len()
    );
    let (mut first, mut lines) = (1, &all[..]);
    if let Some(range) = range {
        let bounds: Vec<f64> = range.iter().filter_map(Value::as_f64).collect();
        let [start, end] = bounds[..] else {
            return Err(ToolError::new(
                "Invalid `view_range`. It should be a list of two integers.",
            ));
        };
        let (from, to) = (js::number_to_string(start), js::number_to_string(end));
        let invalid =
            |what: String| ToolError::new(format!("Invalid `view_range`: [{from}, {to}]. {what}"));
        if start < 1.0 || start > count {
            return Err(invalid(format!(
                "Its first element `{from}` should be within the range of lines of the file: \
                 [1, {}]",
                all.len()
            )));
        }
        if end > count {
            return Err(invalid(format!(
                "Its second element `{to}` should be smaller than the number of lines in the \
                 file: `{}`",
                all.len()
            )));
        }
        if end != -1.0 && end < start {
            return Err(invalid(format!(
                "Its second element `{to}` should be larger or equal than its first `{from}`"
            )));
        }
        first = start as usize;
        let last = if end == -1.0 { all.len() } else { end as usize };
        lines = &all[first - 1..last];
        header.push_str(&format!(" with view_range=[{from}, {to}]"));
    }
    let numbered: Vec<String> = lines
        .iter()
        .enumerate()
        .map(|(index, line)| format!("{:>6}  {line}", first + index))
        .collect();
    Ok(format!("{header}:\n{}\n", numbered.join("\n")))
}

/// The folder and what is in it, two levels deep.
fn list(call: &ToolCall<'_>, root: &FsTarget) -> Result<String, ToolError> {
    fn visit(
        call: &ToolCall<'_>,
        folder: &FsTarget,
        depth: u32,
        rows: &mut Vec<(char, String)>,
    ) -> Result<(), ToolError> {
        if call.cancel.is_cancelled() {
            return Err(FsError::new(FsErrorCode::Aborted, "list aborted").into());
        }
        for entry in local::list_dir(&call.session.host, folder).map_err(fs_error)? {
            let name = entry.name.as_str();
            if name.starts_with('.') || name == "node_modules" || name == "__pycache__" {
                continue;
            }
            let kind = if entry.is_dir {
                'd'
            } else if entry.is_file {
                'f'
            } else {
                '?'
            };
            rows.push((kind, entry.target.display_path.clone()));
            if entry.is_dir && depth < 2 {
                visit(call, &entry.target, depth + 1, rows)?;
            }
        }
        Ok(())
    }
    let shown = &root.display_path;
    let mut rows = vec![('d', shown.clone())];
    visit(call, root, 1, &mut rows)?;
    // As JavaScript compares strings, by UTF-16 units.
    rows.sort_by(|left, right| left.1.encode_utf16().cmp(right.1.encode_utf16()));
    let listing: String = rows
        .iter()
        .map(|(kind, path)| format!("{kind}\t{path}\n"))
        .collect();
    Ok(format!(
        "Here're the files and directories up to 2 levels deep in {shown}, excluding hidden \
         items, node_modules, and Python cache directories:\n{}\n",
        clip(listing)
    ))
}

/// What the model reads of a change, and the change for its row.
fn changed(said: String, path: &str, before: Option<&str>, after: &str) -> ToolOutput {
    let mut output = ToolOutput::text(said);
    output.details.changes = vec![ToolChange::between(path, before, Some(after))];
    output
}

fn create(call: &ToolCall<'_>, path: &str, arguments: &Object) -> Result<ToolOutput, ToolError> {
    let content = required(arguments, "file_text", "create")?;
    let target = target(call, path)?;
    let shown = &target.display_path;
    if local::probe(&target.key).map_err(fs_error)?.is_some() {
        return Err(ToolError::new(format!(
            "File already exists at: {shown}. Cannot overwrite files using command `create`."
        )));
    }
    let intent = call.session.observations.write_intent(&target);
    save(call, &target, content, &intent)?;
    let said = format!("New file created successfully at: {shown}");
    Ok(changed(said, path, None, content))
}

/// The text of a file a command is about to change, and the version the change starts from: a
/// file nobody read is refused.
fn read_to_change(
    call: &ToolCall<'_>,
    target: &FsTarget,
    command: &str,
    version: FsVersion,
    refused: &str,
) -> Result<(String, WriteIntent), ToolError> {
    let found = existing(call, target, command)?;
    if !found.is_file {
        return Err(FsError::new(
            FsErrorCode::NotRegularFile,
            format!(
                "cannot {refused} \"{}\": not a regular file",
                target.display_path
            ),
        )
        .into());
    }
    let content = local::read_text(target).map_err(fs_error)?;
    Ok((content, WriteIntent::ReplaceIfVersion(version)))
}

fn str_replace(
    call: &ToolCall<'_>,
    path: &str,
    arguments: &Object,
) -> Result<ToolOutput, ToolError> {
    if arguments.get("new_str") == Some(&Value::Null) {
        return Err(ToolError::new(
            "Parameter `new_str` must be omitted or contain a string for command: str_replace",
        ));
    }
    let target = target(call, path)?;
    let version = call
        .session
        .observations
        .edit_version(&target)
        .map_err(fs_error)?;
    let old = required(arguments, "old_str", "str_replace")?;
    if old.is_empty() {
        return Err(ToolError::new(
            "Parameter `old_str` is empty for command: str_replace",
        ));
    }
    let new = text(arguments, "new_str").unwrap_or_default();
    let (before, intent) = read_to_change(call, &target, "str_replace", version, "edit")?;
    let shown = &target.display_path;
    let offsets: Vec<usize> = before.match_indices(old).map(|(at, _)| at).collect();
    let Some(&at) = offsets.first() else {
        return Err(FsError::new(
            FsErrorCode::EditNotFound,
            format!(
                "No replacement was performed, old_str `{old}` did not appear verbatim in \
                 {shown}."
            ),
        )
        .into());
    };
    if offsets.len() > 1 {
        let (mut line, mut counted) = (1, 0);
        let lines: Vec<String> = offsets
            .iter()
            .map(|&at| {
                line += before[counted..at].matches('\n').count();
                counted = at;
                line.to_string()
            })
            .collect();
        return Err(FsError::new(
            FsErrorCode::AmbiguousEdit,
            format!(
                "No replacement was performed. Multiple occurrences of old_str `{old}` in lines \
                 [{}]. Please ensure it is unique",
                lines.join(", ")
            ),
        )
        .into());
    }
    let after = [&before[..at], new, &before[at + old.len()..]].concat();
    save(call, &target, &after, &intent)?;
    let said = format!("The file {shown} has been edited successfully.");
    Ok(changed(said, path, Some(&before), &after))
}

fn insert(call: &ToolCall<'_>, path: &str, arguments: &Object) -> Result<ToolOutput, ToolError> {
    let Some(at) = arguments.get("insert_line").and_then(Value::as_f64) else {
        return Err(ToolError::new(
            "Parameter `insert_line` is required for command: insert",
        ));
    };
    let new = required(arguments, "new_str", "insert")?;
    let target = target(call, path)?;
    let version = call
        .session
        .observations
        .edit_version(&target)
        .map_err(fs_error)?;
    let (before, intent) = read_to_change(call, &target, "insert", version, "insert into")?;
    let mut lines: Vec<&str> = before.split('\n').collect();
    if at.fract() != 0.0 || at < 0.0 || at > lines.len() as f64 {
        return Err(ToolError::new(format!(
            "Invalid `insert_line` parameter: {}. It should be within the range of lines of the \
             file: [0, {}]",
            js::number_to_string(at),
            lines.len()
        )));
    }
    let at = at as usize;
    lines.splice(at..at, new.split('\n'));
    let after = lines.join("\n");
    save(call, &target, &after, &intent)?;
    let said = format!(
        "The file {} has been edited successfully.",
        target.display_path
    );
    Ok(changed(said, path, Some(&before), &after))
}

impl Tool for StrReplaceEditor {
    fn schema(&self) -> &ToolSchema {
        &self.0
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let path = text(arguments, "path").unwrap_or_default();
        match text(arguments, "command").unwrap_or_default() {
            "view" => {
                let range = arguments.get("view_range").and_then(Value::as_array);
                view(call, path, range.map(Vec::as_slice)).map(ToolOutput::text)
            }
            "create" => create(call, path, arguments),
            "str_replace" => str_replace(call, path, arguments),
            "insert" => insert(call, path, arguments),
            other => Err(ToolError::new(format!("unknown command: {other}"))),
        }
    }
}
