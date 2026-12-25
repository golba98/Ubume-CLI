//! The project's own instructions for providers, read from its `AGENTS.md`.

use std::fs;

use serde::{Deserialize, Serialize};
use ubume_text::js;

use crate::path::Flavor;
use crate::workspace::workspace_files::{node_fs_error, node_read_file_error};
use crate::workspace::workspace_root::strip_verbatim_prefix;

/// The project's instructions and the file they were read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInstructions {
    /// The file the instructions came from.
    pub path: String,
    /// The instructions, trimmed.
    pub content: String,
}

/// The outcome of looking for project instructions. Finding none is not an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ProjectInstructionsLoadResult {
    /// Instructions were found.
    Loaded {
        /// The instructions and their file.
        instructions: ProjectInstructions,
    },
    /// No file holds any instructions.
    Missing,
    /// A file was found but could not be read.
    Error {
        /// The file that could not be read.
        path: String,
        /// Why it could not be read.
        message: String,
    },
}

/// The largest instruction file that is read.
const MAX_PROJECT_INSTRUCTIONS_BYTES: u64 = 256 * 1024;

fn is_inside_root(root_real_path: &str, candidate_real_path: &str, flavor: Flavor) -> bool {
    let prefix = if root_real_path.ends_with(flavor.sep()) {
        root_real_path.to_string()
    } else {
        format!("{root_real_path}{}", flavor.sep())
    };
    candidate_real_path == root_real_path || candidate_real_path.starts_with(&prefix)
}

/// `realpathSync`. The reference's runtime names `lstat` in its failures, and so do the callers.
fn real_path(path: &str) -> Result<String, std::io::Error> {
    fs::canonicalize(path).map(|real| strip_verbatim_prefix(&real.to_string_lossy()))
}

/// Looks at one candidate without following links: every component must be a real folder and
/// the last a regular file within the size cap, and the real path must stay in the workspace.
/// `Ok(None)` means the file is missing or blank.
fn load_candidate(
    workspace_root: &str,
    relative_path: &str,
    candidate_path: &str,
    root_real_path: &str,
    flavor: Flavor,
) -> Result<Option<String>, String> {
    let segments: Vec<&str> = relative_path
        .split(['\\', '/'])
        .filter(|segment| !segment.is_empty())
        .collect();
    let mut current = workspace_root.to_string();
    for (index, segment) in segments.iter().enumerate() {
        current = flavor.join(&[&current, segment]);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(node_fs_error(&error, "lstat", &current, None)),
        };
        if metadata.file_type().is_symlink() {
            return Err("Project instruction path cannot be a symlink.".to_string());
        }
        if index + 1 < segments.len() {
            if !metadata.is_dir() {
                return Err("Project instruction parent path is not a directory.".to_string());
            }
        } else {
            if !metadata.is_file() {
                return Err("Project instruction path must be a regular file.".to_string());
            }
            if metadata.len() > MAX_PROJECT_INSTRUCTIONS_BYTES {
                return Err(format!(
                    "Project instruction file exceeds maximum size ({MAX_PROJECT_INSTRUCTIONS_BYTES} bytes)."
                ));
            }
        }
    }
    let resolved = real_path(candidate_path)
        .map_err(|error| node_fs_error(&error, "lstat", candidate_path, None))?;
    if !is_inside_root(root_real_path, &resolved, flavor) {
        return Err("Project instruction path resolves outside the workspace.".to_string());
    }
    let bytes = fs::read(&resolved).map_err(|error| node_read_file_error(&error, &resolved))?;
    let text = String::from_utf8_lossy(&bytes);
    let content = js::trim(&text);
    Ok((!content.is_empty()).then(|| content.to_string()))
}

/// Reads the first non-blank `AGENTS.md` in the workspace root, else `.codex/AGENTS.md`, with
/// surrounding whitespace removed. A symbolic link, a file that is not a regular file, one over
/// 256 KiB or one whose real path leaves the workspace is an error, reported only when no other
/// candidate loads; so is a workspace root that cannot be resolved. Nothing found is `Missing`.
pub fn load_project_instructions(
    workspace_root: &str,
    flavor: Flavor,
) -> ProjectInstructionsLoadResult {
    let root_real_path = match real_path(workspace_root) {
        Ok(real) => real,
        Err(error) => {
            return ProjectInstructionsLoadResult::Error {
                path: workspace_root.to_string(),
                message: node_fs_error(&error, "lstat", workspace_root, None),
            };
        }
    };
    let candidates = [
        "AGENTS.md".to_string(),
        flavor.join(&[".codex", "AGENTS.md"]),
    ];
    let mut first_error = None;
    for relative_path in &candidates {
        let candidate_path = flavor.join(&[workspace_root, relative_path]);
        match load_candidate(
            workspace_root,
            relative_path,
            &candidate_path,
            &root_real_path,
            flavor,
        ) {
            Ok(Some(content)) => {
                return ProjectInstructionsLoadResult::Loaded {
                    instructions: ProjectInstructions {
                        path: candidate_path,
                        content,
                    },
                };
            }
            Ok(None) => {}
            Err(message) => {
                first_error.get_or_insert(ProjectInstructionsLoadResult::Error {
                    path: candidate_path,
                    message,
                });
            }
        }
    }
    first_error.unwrap_or(ProjectInstructionsLoadResult::Missing)
}
