//! What `glob` and `grep` share: the walk the reference's ripgrep makes, and its failures.
//! References: `dsh-tool-fs-search` `search-core.ts` and ripgrep 15.0.0.
//!
//! The walk is built from the crates ripgrep is built from (`ignore`, `globset`, `grep-*`), so
//! no program has to be shipped beside this one.

use std::error::Error;
use std::path::{Path, PathBuf};

use ignore::overrides::{Override, OverrideBuilder};
use ignore::{DirEntry, WalkBuilder};
use ubume_core::Host;

use crate::tool::{ToolCall, ToolError};

const STDERR_MAX_BYTES: usize = 64 * 1024;
/// How much raw output the reference keeps of one search.
pub(super) const RAW_OUTPUT_MAX_BYTES: usize = 20_000_000;

fn error(code: &'static str, message: String) -> ToolError {
    ToolError::with_info("SearchError", code, message)
}

pub(super) fn aborted(tool: &str) -> ToolError {
    error(
        "SEARCH_ABORTED",
        format!("{tool} was aborted before completion (tool timeout or caller cancellation)"),
    )
}

pub(super) fn overflow(tool: &str) -> ToolError {
    error(
        "SEARCH_RAW_OUTPUT_OVERFLOW",
        format!(
            "{tool} produced more raw output than the subprocess seam retained within the \
             {RAW_OUTPUT_MAX_BYTES}-byte cap; narrow pattern, path, or include and retry"
        ),
    )
}

/// The failure ripgrep ends with when it prints `stderr` and exits with 2.
pub(super) fn failed(tool: &str, stderr: &str) -> ToolError {
    let mut start = stderr.len().saturating_sub(STDERR_MAX_BYTES);
    while !stderr.is_char_boundary(start) {
        start += 1;
    }
    let cut = if start > 0 { " [stderr truncated]" } else { "" };
    let tail = format!("{}{cut}", ubume_text::js::trim(&stderr[start..]));
    let lower = tail.to_ascii_lowercase();
    if lower.contains("regex parse error") || lower.contains("error parsing glob") {
        error(
            "SEARCH_INVALID_PATTERN",
            format!("{tool} pattern rejected by ripgrep: {tail}"),
        )
    } else {
        error(
            "SEARCH_FAILED",
            format!("{tool} search failed (exit 2): {tail}"),
        )
    }
}

/// Refuses what would keep the reference's program from starting.
pub(super) fn start(
    tool: &str,
    call: &ToolCall<'_>,
    arguments: &[Option<&str>],
) -> Result<(), ToolError> {
    if call.cancel.is_cancelled() {
        return Err(aborted(tool));
    }
    let unusable = arguments.iter().flatten().any(|value| value.contains('\0'))
        || !Path::new(&call.session.cwd).is_dir();
    if unusable {
        return Err(error(
            "SEARCH_FAILED",
            format!("{tool} could not start its search command (ripgrep launch failed)"),
        ));
    }
    Ok(())
}

/// Where a search starts, and how the files it finds are named.
pub(super) struct Root<'a> {
    host: &'a Host,
    cwd: &'a str,
    /// The `path` argument.
    argument: Option<&'a str>,
    pub walk: PathBuf,
}

impl<'a> Root<'a> {
    pub(super) fn new(host: &'a Host, cwd: &'a str, argument: Option<&'a str>) -> Root<'a> {
        let walk = match argument {
            // Without its `.` parts, so that a glob sees `src/a` and not `./src/a`. A `..`
            // stays: the system resolves it.
            Some(path) => Path::new(cwd).join(path).components().collect(),
            None => PathBuf::from(cwd),
        };
        Root {
            host,
            cwd,
            argument,
            walk,
        }
    }

    /// The path of a file as ripgrep prints it.
    pub(super) fn printed(&self, path: &Path) -> String {
        let below = path.strip_prefix(&self.walk).unwrap_or(path);
        match self.argument {
            None => below.to_string_lossy().into_owned(),
            Some(argument) if below.as_os_str().is_empty() => argument.to_string(),
            Some(argument) => Path::new(argument)
                .join(below)
                .to_string_lossy()
                .into_owned(),
        }
    }

    /// The path as the model reads it: absolute paths below the folder become relative.
    pub(super) fn shown(&self, printed: String) -> String {
        let flavor = self.host.flavor();
        if !flavor.is_absolute(&printed) {
            return printed;
        }
        let below = flavor.relative(self.cwd, self.cwd, &printed);
        let separator = if self.host.platform.is_windows() {
            '\\'
        } else {
            '/'
        };
        if below.is_empty() {
            ".".to_string()
        } else if below == ".." || below.starts_with(&format!("..{separator}")) {
            printed
        } else {
            below
        }
    }

    /// The line ripgrep prints for something it could not walk. `always_full` is how the
    /// listing of files words it; a search does so only for the root itself.
    pub(super) fn complaint(&self, failure: &ignore::Error, always_full: bool) -> String {
        let Some((path, cause)) = place(failure) else {
            return format!("rg: {failure}\n");
        };
        let mut printed = self.printed(path);
        if self.argument.is_none() {
            printed = format!("./{printed}");
        }
        // The walk wraps the system's error in one that names the path again.
        let cause = match cause.io_error() {
            Some(wrapped) => wrapped
                .source()
                .map_or_else(|| wrapped.to_string(), ToString::to_string),
            None => cause.to_string(),
        };
        if always_full || path == self.walk {
            format!("rg: {printed}: IO error for operation on {printed}: {cause}\n")
        } else {
            format!("rg: {printed}: {cause}\n")
        }
    }

    /// The overrides `--glob` makes, matched against paths below the folder.
    pub(super) fn overrides(&self, tool: &str, globs: &[&str]) -> Result<Override, ToolError> {
        let rejected = |failure: ignore::Error| failed(tool, &format!("rg: {failure}"));
        let mut builder = OverrideBuilder::new(self.cwd);
        for glob in globs {
            builder.add(glob).map_err(rejected)?;
        }
        builder.build().map_err(rejected)
    }

    /// A walk with ripgrep's defaults: links are not followed.
    pub(super) fn walker(&self, overrides: Override) -> WalkBuilder {
        let mut walker = WalkBuilder::new(&self.walk);
        walker.current_dir(self.cwd).overrides(overrides);
        walker
    }
}

/// The path a walk failed at, and why.
fn place(failure: &ignore::Error) -> Option<(&Path, &ignore::Error)> {
    match failure {
        ignore::Error::WithPath { path, err } => Some((path, err)),
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
            place(err)
        }
        _ => None,
    }
}

/// Whether ripgrep searches or lists this entry: a file, or the path it was given when that is
/// not a folder.
pub(super) fn is_haystack(entry: &DirEntry) -> bool {
    let kind = entry.file_type();
    let folder = kind.is_some_and(|kind| kind.is_dir())
        || (entry.path_is_symlink() && entry.path().is_dir());
    (entry.depth() == 0 && !folder) || kind.is_some_and(|kind| kind.is_file())
}

/// The bytes a result takes in the log.
pub(super) fn serialized_size(value: &ubume_json::Value) -> usize {
    ubume_json::stringify(value).len()
}
