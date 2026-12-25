//! `glob`: the files whose paths match a pattern, oldest first. Reference:
//! `dsh-tool-fs-search` `glob.ts`, with `rg --files --sort=modified --no-ignore --hidden`.

use std::time::{Duration, SystemTime};

use ubume_json::{Object, Value, json};
use ubume_text::js;

use super::search::{self, Root};
use super::{schema, text};
use crate::message::ToolSchema;
use crate::tool::{SPILL_HINT, Tool, ToolCall, ToolError, ToolOutput};

const MAX_RESULTS: usize = 100;
const MAX_META_BYTES: usize = 65_536;
/// The stores of version control, which a listing never shows.
const VERSION_CONTROL: [&str; 6] = [".git", ".svn", ".hg", ".bzr", ".jj", ".sl"];

pub(super) struct Glob(ToolSchema);

impl Glob {
    pub(super) fn new() -> Glob {
        Glob(schema(
            "glob",
            "Find files whose paths match a glob pattern. Returns matching file paths — never \
             directories — including hidden and ignored files (VCS metadata directories are \
             excluded). Up to 100 paths come back in modification-time order; a larger result \
             returns the first 100 paths in modification-time order, says so, and reports where \
             the complete sorted list was saved. This tool does not enumerate directory entries.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Glob pattern to match file paths against (e.g. \
                            \"**/*.ts\", \"src/**/*.test.js\"). A pattern with no \"/\" matches \
                            the basename at any depth, so \"*\" and \"*.ts\" both search the whole \
                            tree; include a separator to anchor the depth."
                    },
                    "path": {
                        "type": "string",
                        "description": "Directory to search in. Defaults to the session \
                            workspace; a relative path resolves against it."
                    }
                },
                "required": ["pattern"]
            }),
        ))
    }
}

/// Every file that matches, in the order of its last change.
fn find(pattern: &str, path: Option<&str>, call: &ToolCall<'_>) -> Result<Vec<String>, ToolError> {
    search::start("glob", call, &[Some(pattern), path])?;
    let session = call.session;
    let root = Root::new(&session.host, &session.cwd, path);
    let excluded: Vec<String> = VERSION_CONTROL
        .iter()
        .flat_map(|name| [format!("!**/{name}"), format!("!**/{name}/**")])
        .collect();
    let mut globs = vec![pattern];
    globs.extend(excluded.iter().map(String::as_str));
    let mut walker = root.walker(root.overrides("glob", &globs)?);
    walker
        .hidden(false)
        .ignore(false)
        .parents(false)
        .git_ignore(false)
        .git_exclude(false)
        .git_global(false);

    let mut found: Vec<(Option<SystemTime>, String)> = Vec::new();
    let mut stderr = String::new();
    let mut raw = 0;
    for entry in walker.build() {
        if call.cancel.is_cancelled() {
            return Err(search::aborted("glob"));
        }
        match entry {
            Ok(entry) if search::is_haystack(&entry) => {
                let printed = root.printed(entry.path());
                raw += printed.len() + 1;
                if raw > search::RAW_OUTPUT_MAX_BYTES {
                    return Err(search::overflow("glob"));
                }
                let changed = std::fs::metadata(entry.path())
                    .and_then(|metadata| metadata.modified())
                    .ok();
                found.push((changed, printed));
            }
            Ok(_) => {}
            Err(failure) => stderr.push_str(&root.complaint(&failure, true)),
        }
    }
    if !stderr.is_empty() {
        return Err(search::failed("glob", &stderr));
    }
    found.sort_by_key(|(changed, _)| *changed);
    // The reference reads one path a line, so a name with a line break counts as two.
    Ok(found
        .iter()
        .flat_map(|(_, printed)| printed.split('\n'))
        .filter(|line| !line.is_empty())
        .map(|line| root.shown(line.to_string()))
        .collect())
}

/// What the interface gets: the paths shown, as many as fit.
fn meta(mut paths: Vec<String>, total: usize) -> Value {
    let mut truncated = paths.len() < total;
    loop {
        let meta = json!({
            "shape": "paths",
            "paths": paths,
            "truncated": truncated,
            "total": total,
        });
        if paths.len() <= 1 || search::serialized_size(&meta) <= MAX_META_BYTES {
            return meta;
        }
        paths.pop();
        truncated = true;
    }
}

impl Tool for Glob {
    fn schema(&self) -> &ToolSchema {
        &self.0
    }

    fn timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(30))
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let pattern = text(arguments, "pattern").unwrap_or_default();
        let path = text(arguments, "path");
        if js::trim(pattern).is_empty() {
            return Err(ToolError::new("pattern must be a non-empty string"));
        }
        if path.is_some_and(|path| js::trim(path).is_empty()) {
            return Err(ToolError::new("path must be a non-empty string when given"));
        }
        let mut paths = find(pattern, path, call)?;
        let total = paths.len();
        let body = if total == 0 {
            "No files found".to_string()
        } else if total <= MAX_RESULTS {
            paths.join("\n")
        } else {
            let session = call.session;
            let saved = session
                .spill
                .save(&session.id, "glob-results.txt", &paths.join("\n"));
            paths.truncate(MAX_RESULTS);
            let recovery = match saved {
                Ok(place) => format!("Full sorted result stored at: {place}. {SPILL_HINT}"),
                Err(_) => "The complete result could not be saved; narrow pattern or path to see \
                           more."
                    .to_string(),
            };
            format!(
                "{}\n\n(Showing {MAX_RESULTS} of {total} paths. {recovery})",
                paths.join("\n")
            )
        };
        let mut output = ToolOutput::text(body);
        output.meta = Some(meta(paths, total));
        Ok(output)
    }
}
