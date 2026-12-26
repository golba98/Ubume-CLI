//! `read`: a numbered window into a text file. Reference: `dsh-tool-fs` `read-render.ts` and
//! `read.ts`.

use ubume_json::{Object, Value, json};
use ubume_text::js;

use super::{fs_error, head_utf16, number, resolve, schema, session_cwd, text};
use crate::fs::{FsError, FsErrorCode, FsTarget, Observation, local};
use crate::message::ToolSchema;
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

const LINE_LIMIT: usize = 2000;
const MAX_LINE_LENGTH: usize = 2000;
const MAX_BYTES: usize = 50 * 1024;
const STREAM_MIN_SIZE: u64 = 10 * 1024 * 1024;

pub(super) struct Read(ToolSchema);

impl Read {
    pub(super) fn new() -> Read {
        Read(schema(
            "read",
            "Read a UTF-8 text file and return line-numbered content.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": {
                        "type": "string",
                        "description": "Path to read, resolved by the filesystem backend."
                    },
                    "offset": {
                        "type": "number",
                        "description": "1-based first line to return. Defaults to 1."
                    },
                    "limit": {
                        "type": "number",
                        "description": "Maximum number of lines to return. Defaults to 2000."
                    }
                },
                "required": ["file_path"]
            }),
        ))
    }
}

/// The lines of the window, while the file goes by.
struct Window {
    offset: f64,
    limit: usize,
    /// The start of the line being read; only as much as can be shown is kept.
    line: String,
    line_units: usize,
    total: usize,
    lines: Vec<(usize, String)>,
    bytes: usize,
    full: bool,
}

impl Window {
    fn push(&mut self, chunk: &str) {
        let mut pieces = chunk.split('\n').peekable();
        while let Some(piece) = pieces.next() {
            for scalar in piece.chars() {
                if self.line_units > MAX_LINE_LENGTH {
                    break;
                }
                self.line.push(scalar);
                self.line_units += scalar.len_utf16();
            }
            if pieces.peek().is_some() {
                self.flush();
            }
        }
    }

    fn flush(&mut self) {
        let mut line = std::mem::take(&mut self.line);
        // A character past the end of the buffer was cut in half there, so a `\r` before it
        // is not at the end.
        let ends_in_return = self.line_units <= MAX_LINE_LENGTH + 1 && line.ends_with('\r');
        self.line_units = 0;
        if ends_in_return {
            line.pop();
        }
        self.total += 1;
        if self.full || (self.total as f64) < self.offset || self.lines.len() >= self.limit {
            return;
        }
        if js::utf16_len(&line) > MAX_LINE_LENGTH {
            line = format!(
                "{}... (line truncated to {MAX_LINE_LENGTH} chars)",
                head_utf16(&line, MAX_LINE_LENGTH)
            );
        }
        let size = line.len() + usize::from(!self.lines.is_empty());
        if self.bytes + size > MAX_BYTES {
            self.full = true;
            return;
        }
        self.bytes += size;
        self.lines.push((self.total, line));
    }
}

/// The language a viewer highlights the file as.
fn language(path: &str) -> Option<&'static str> {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let (stem, extension) = base.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    Some(match extension.to_lowercase().as_str() {
        "ts" | "mts" | "cts" => "ts",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "js",
        "jsx" => "jsx",
        "json" | "jsonc" => "json",
        "py" => "py",
        "rb" => "rb",
        "go" => "go",
        "rs" => "rs",
        "java" => "java",
        "c" | "h" => "c",
        "cc" | "cpp" | "hpp" | "cxx" => "cpp",
        "cs" => "cs",
        "kt" => "kotlin",
        "swift" => "swift",
        "php" => "php",
        "sh" | "bash" | "zsh" => "sh",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "ini" => "ini",
        "md" | "markdown" => "md",
        "mdx" => "mdx",
        "html" | "htm" => "html",
        "css" => "css",
        "scss" => "scss",
        "less" => "less",
        "sql" => "sql",
        "xml" => "xml",
        "lua" => "lua",
        _ => return None,
    })
}

fn positive_integer(value: f64, name: &str) -> Result<f64, ToolError> {
    if !value.is_finite() || value.fract() != 0.0 || value < 1.0 {
        return Err(ToolError::new(format!("{name} must be a positive integer")));
    }
    Ok(value)
}

fn window(
    target: &FsTarget,
    size: u64,
    offset: f64,
    limit: usize,
    call: &ToolCall<'_>,
) -> Result<Window, FsError> {
    let mut window = Window {
        offset,
        limit,
        line: String::new(),
        line_units: 0,
        total: 0,
        lines: Vec::new(),
        bytes: 0,
        full: false,
    };
    if size >= STREAM_MIN_SIZE {
        local::stream_text(target, call.cancel, &mut |chunk| window.push(chunk))?;
    } else {
        window.push(&local::read_text(target)?);
    }
    if !window.line.is_empty() {
        window.flush();
    }
    if !window.full && offset > window.total as f64 && !(window.total == 0 && offset == 1.0) {
        return Err(FsError::new(
            FsErrorCode::NotFound,
            format!(
                "offset {} is out of range for \"{}\" ({} lines)",
                js::number_to_string(offset),
                target.display_path,
                window.total
            ),
        ));
    }
    Ok(window)
}

impl Tool for Read {
    fn schema(&self) -> &ToolSchema {
        &self.0
    }

    fn runs_in_parallel(&self, _arguments: &Object) -> bool {
        true
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let path = text(arguments, "file_path").unwrap_or_default();
        if js::trim(path).is_empty() {
            return Err(ToolError::new("file_path must be a non-empty string"));
        }
        let offset = number(arguments, "offset")
            .map_or(Ok(1.0), |value| positive_integer(value, "offset"))?;
        let limit = number(arguments, "limit").map_or(Ok(LINE_LIMIT as f64), |value| {
            positive_integer(value, "limit")
        })?;
        if limit > LINE_LIMIT as f64 {
            return Err(ToolError::new(format!(
                "limit must be less than or equal to {LINE_LIMIT}"
            )));
        }
        let limit = limit as usize;

        let session = call.session;
        let target = resolve(session, &session_cwd(&session.cwd, path), path)?;
        let shown = &target.display_path;
        let cannot = |code, what: &str| {
            fs_error(FsError::new(
                code,
                format!("cannot read \"{shown}\": {what}"),
            ))
        };
        let Some(found) = local::probe(&target.key).map_err(fs_error)? else {
            session.observations.observe(&target, Observation::Absent);
            return Err(cannot(FsErrorCode::NotFound, "not found"));
        };
        if !found.is_file {
            return Err(cannot(FsErrorCode::NotRegularFile, "not a regular file"));
        }
        let window = window(&target, found.size, offset, limit, call).map_err(fs_error)?;
        session
            .observations
            .observe(&target, Observation::Present(found.version));

        // A window that was read has an offset within the file.
        let offset = offset as usize;
        let end = window
            .lines
            .last()
            .map_or(offset.saturating_sub(1), |(number, _)| *number);
        let footer = if window.lines.len() < limit && end < window.total {
            format!(
                "(Output capped. Showing lines {offset}-{end}. Use offset={} to continue.)",
                end + 1
            )
        } else if end < window.total {
            format!(
                "(Showing lines {offset}-{end} of {}. Use offset={} to continue.)",
                window.total,
                end + 1
            )
        } else {
            format!("(End of file - total {} lines)", window.total)
        };
        let numbered: Vec<String> = window
            .lines
            .iter()
            .map(|(number, line)| format!("{number}: {line}"))
            .collect();
        let body = if numbered.is_empty() {
            footer
        } else {
            format!("{}\n\n{footer}", numbered.join("\n"))
        };

        let lines: Vec<Value> = window
            .lines
            .into_iter()
            .map(|(number, line)| json!({ "number": number, "text": line }))
            .collect();
        let mut meta = json!({
            "path": shown,
            "offset": offset,
            "lines": lines,
            "totalLines": window.total,
        });
        if let (Some(language), Value::Object(meta)) = (language(shown), &mut meta) {
            meta.insert("lang".into(), language.into());
        }
        let mut output = ToolOutput::text(format!(
            "<path>{shown}</path>\n<type>file</type>\n<content>\n{body}\n</content>"
        ));
        output.meta = Some(meta);
        Ok(output)
    }
}
