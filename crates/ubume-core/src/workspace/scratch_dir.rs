//! Per-session scratch folders, `.ubume/scratch/<session>` inside the workspace, where the
//! Local agent keeps throwaway test and debug files: named without touching the disk, created
//! only when a tool targets them, removed again when unused, and pruned when stale.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use regex::Regex;

use crate::clock::Millis;
use crate::config::atomic_file::create_private_dir_all;
use crate::path::Flavor;
use crate::workspace::checkpoints::sys;
use crate::workspace::workspace_files::node_fs_error;
use crate::workspace::workspace_root::strip_verbatim_prefix;

/// Where agent throwaway files (test harnesses, probe scripts, logs) live, relative to the
/// workspace.
pub const SCRATCH_RELATIVE_DIR: &str = ".ubume/scratch";

/// How old a session scratch folder may grow before it is pruned: seven days.
pub const DEFAULT_MAX_AGE_MS: Millis = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;

const SCRATCH_GITIGNORE: &str = ".gitignore";

static SAFE_SESSION_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+$").expect("a valid pattern"));

/// A session's scratch folder: its absolute path and its path relative to the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionScratchDir {
    /// The folder's absolute path.
    pub absolute_path: String,
    /// Always written with `/`: `.ubume/scratch/<session>`.
    pub relative_path: String,
}

/// The scratch root, `<workspace>/.ubume/scratch`, without creating it.
pub fn resolve_scratch_root(workspace_root: &str, flavor: Flavor) -> String {
    flavor.join(&[workspace_root, ".ubume", "scratch"])
}

/// Names a session's scratch folder without touching the disk. A session id may only hold
/// letters, digits, `_` and `-`, so it can never leave the scratch root.
pub fn describe_session_scratch_dir(
    workspace_root: &str,
    session_id: &str,
    flavor: Flavor,
) -> Result<SessionScratchDir, String> {
    if !SAFE_SESSION_ID.is_match(session_id) {
        return Err(format!("Unsafe scratch session id: {session_id}"));
    }
    Ok(SessionScratchDir {
        absolute_path: flavor.join(&[&resolve_scratch_root(workspace_root, flavor), session_id]),
        relative_path: format!("{SCRATCH_RELATIVE_DIR}/{session_id}"),
    })
}

/// Whether a tool path or shell command targets the workspace scratch folder, with either
/// kind of slash.
pub fn mentions_scratch_dir(value: &str) -> bool {
    value.replace('\\', "/").contains(SCRATCH_RELATIVE_DIR)
}

/// `realpathSync` as the reference's runtime returns it. Its failures name `lstat`, so callers
/// report them under that name.
fn real_path(path: &str) -> io::Result<String> {
    fs::canonicalize(path).map(|real| strip_verbatim_prefix(&real.to_string_lossy()))
}

/// Whether `real_candidate` is `real_root` or lies below it.
fn is_contained_in_real_root(real_root: &str, real_candidate: &str, flavor: Flavor) -> bool {
    let sep = flavor.sep();
    let prefix = if real_root.ends_with(sep) {
        real_root.to_string()
    } else {
        format!("{real_root}{sep}")
    };
    real_candidate == real_root || real_candidate.starts_with(&prefix)
}

/// Checks that `dir_path` is a real folder, not a link, whose real path stays inside
/// `real_root`, and returns that real path.
fn assert_non_symlink_contained_dir(
    real_root: &str,
    dir_path: &str,
    flavor: Flavor,
) -> Result<String, String> {
    let metadata = fs::symlink_metadata(dir_path)
        .map_err(|error| node_fs_error(&error, "lstat", dir_path, None))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!(
            "Unsafe scratch directory (not a real directory): {dir_path}"
        ));
    }
    let real_dir =
        real_path(dir_path).map_err(|error| node_fs_error(&error, "lstat", dir_path, None))?;
    if !is_contained_in_real_root(real_root, &real_dir, flavor) {
        return Err(format!(
            "Scratch directory escapes workspace root: {dir_path}"
        ));
    }
    Ok(real_dir)
}

/// Makes `dir_path` a private (0700) real folder inside `real_root` when it is missing, and
/// refuses one that is a link or not a folder.
fn ensure_non_symlink_contained_dir(
    real_root: &str,
    dir_path: &str,
    flavor: Flavor,
) -> Result<String, String> {
    match fs::symlink_metadata(dir_path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(format!(
                    "Unsafe scratch directory (symlink or non-directory): {dir_path}"
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            create_private_dir_all(Path::new(dir_path))
                .map_err(|error| node_fs_error(&error, "mkdir", dir_path, None))?;
        }
        Err(error) => return Err(node_fs_error(&error, "lstat", dir_path, None)),
    }
    assert_non_symlink_contained_dir(real_root, dir_path, flavor)
}

/// Creates `.ubume/scratch/<session>` in the workspace, each folder private (0700) and none of
/// them a link or a way out of the workspace. The scratch root gets its own `*` `.gitignore`
/// (created exclusively, 0600), so git ignores it without the project's ignore rules changing.
/// It lives in the workspace rather than the system's temporary folder because sandboxed
/// shells can only write to the workspace. Call it only once a tool targets the folder, so
/// sessions that never use it leave no trace.
pub fn ensure_session_scratch_dir(
    workspace_root: &str,
    session_id: &str,
    flavor: Flavor,
) -> Result<SessionScratchDir, String> {
    let scratch = describe_session_scratch_dir(workspace_root, session_id, flavor)?;
    let real_root = real_path(workspace_root)
        .map_err(|error| node_fs_error(&error, "lstat", workspace_root, None))?;
    let ubume_dir = flavor.join(&[workspace_root, ".ubume"]);
    let root = resolve_scratch_root(workspace_root, flavor);

    ensure_non_symlink_contained_dir(&real_root, &ubume_dir, flavor)?;
    let real_scratch_root = ensure_non_symlink_contained_dir(&real_root, &root, flavor)?;

    let gitignore = flavor.join(&[&root, SCRATCH_GITIGNORE]);
    match sys::create_file(Path::new(&gitignore), 0o600, true) {
        Ok(mut file) => file
            .write_all(b"*\n")
            .map_err(|error| node_fs_error(&error, "write", &gitignore, None))?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(node_fs_error(&error, "open", &gitignore, None)),
    }
    let gitignore_metadata = fs::symlink_metadata(&gitignore)
        .map_err(|error| node_fs_error(&error, "lstat", &gitignore, None))?;
    if gitignore_metadata.file_type().is_symlink() || !gitignore_metadata.is_file() {
        return Err(format!(
            "Unsafe scratch .gitignore (symlink or non-file): {gitignore}"
        ));
    }
    let real_gitignore =
        real_path(&gitignore).map_err(|error| node_fs_error(&error, "lstat", &gitignore, None))?;
    if !is_contained_in_real_root(&real_scratch_root, &real_gitignore, flavor) {
        return Err(format!(
            "Scratch .gitignore escapes scratch root: {gitignore}"
        ));
    }

    ensure_non_symlink_contained_dir(&real_scratch_root, &scratch.absolute_path, flavor)?;
    Ok(scratch)
}

/// Removes `dir` when it is a real folder inside `real_root` holding nothing but
/// `ignored_entries`, which go with it. `Ok(false)` when it cannot be listed, is a link, leaves
/// the root, or holds anything else, a link or a folder among the ignored entries included.
fn remove_dir_if_empty(
    real_root: &str,
    dir: &str,
    ignored_entries: &[&str],
    flavor: Flavor,
) -> io::Result<bool> {
    let listing = (|| -> io::Result<Option<Vec<String>>> {
        let metadata = fs::symlink_metadata(dir)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Ok(None);
        }
        if !is_contained_in_real_root(real_root, &real_path(dir)?, flavor) {
            return Ok(None);
        }
        fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<Vec<String>>>()
            .map(Some)
    })();
    let Ok(Some(entries)) = listing else {
        return Ok(false);
    };
    if entries
        .iter()
        .any(|entry| !ignored_entries.contains(&entry.as_str()))
    {
        return Ok(false);
    }
    for entry in &entries {
        let entry_path = flavor.join(&[dir, entry]);
        let metadata = fs::symlink_metadata(&entry_path)?;
        if metadata.file_type().is_symlink() || metadata.is_dir() {
            return Ok(false);
        }
        match fs::remove_file(&entry_path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    fs::remove_dir(dir)?;
    Ok(true)
}

/// Removes a session's scratch folder if it is empty, then the scratch root if only its
/// `.gitignore` is left, then `.ubume` if nothing else lives there, so a session that never
/// used scratch leaves the project untouched. Links are never followed or removed. Failures
/// are ignored: a locked or vanished folder must not break the run that asked for the cleanup.
pub fn remove_unused_session_scratch_dir(workspace_root: &str, session_id: &str, flavor: Flavor) {
    let _ = (|| -> Result<(), ()> {
        let scratch =
            describe_session_scratch_dir(workspace_root, session_id, flavor).map_err(|_| ())?;
        let real_root = real_path(workspace_root).map_err(|_| ())?;
        if fs::symlink_metadata(&scratch.absolute_path).is_ok()
            && !remove_dir_if_empty(&real_root, &scratch.absolute_path, &[], flavor)
                .map_err(|_| ())?
        {
            return Ok(());
        }
        let root = resolve_scratch_root(workspace_root, flavor);
        if !remove_dir_if_empty(&real_root, &root, &[SCRATCH_GITIGNORE], flavor).map_err(|_| ())? {
            return Ok(());
        }
        remove_dir_if_empty(
            &real_root,
            &flavor.join(&[workspace_root, ".ubume"]),
            &[],
            flavor,
        )
        .map_err(|_| ())?;
        Ok(())
    })();
}

/// A file's modification time as Node's `mtimeMs`.
fn modified_ms(metadata: &fs::Metadata) -> Option<Millis> {
    let modified = metadata.modified().ok()?;
    Some(match modified.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as f64 * 1000.0 + f64::from(after.subsec_nanos()) / 1e6,
        Err(before) => {
            let before = before.duration();
            -(before.as_secs() as f64 * 1000.0 + f64::from(before.subsec_nanos()) / 1e6)
        }
    })
}

/// Removes session scratch folders last modified more than `max_age_ms` (default seven days)
/// before `now_ms`, except `keep`. A scratch root that is a link or leaves the workspace is
/// left alone, as is every entry that is a link or whose real path leaves the scratch root.
/// Failures are ignored: a locked or vanished folder must not break the run that asked for the
/// pruning.
pub fn prune_stale_scratch_dirs(
    workspace_root: &str,
    keep: Option<&str>,
    max_age_ms: Option<Millis>,
    now_ms: Millis,
    flavor: Flavor,
) {
    let root = resolve_scratch_root(workspace_root, flavor);
    let cutoff = now_ms - max_age_ms.unwrap_or(DEFAULT_MAX_AGE_MS);
    let Ok(real_root) = real_path(workspace_root) else {
        return;
    };
    let Ok(real_scratch_root) = assert_non_symlink_contained_dir(&real_root, &root, flavor) else {
        return;
    };
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_directory = entry
            .file_type()
            .is_ok_and(|kind| kind.is_dir() && !kind.is_symlink());
        if !is_directory || Some(name.as_str()) == keep {
            continue;
        }
        let dir = flavor.join(&[&root, &name]);
        let Ok(metadata) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let Ok(real_dir) = real_path(&dir) else {
            continue;
        };
        if !is_contained_in_real_root(&real_scratch_root, &real_dir, flavor) {
            continue;
        }
        if modified_ms(&metadata).is_some_and(|modified| modified < cutoff) {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
