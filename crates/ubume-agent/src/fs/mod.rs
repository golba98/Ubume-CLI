//! Files as the tools see them: resolved targets, versions, and what a session knows about each
//! file. Reference: `dsh-fs`, `dsh-fs-local`, `dsh-fs-sandbox` and `dsh-fs-observation-policy`.

pub mod fence;
pub mod local;
mod sys;

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use ubume_core::Host;
use ubume_core::node_error::path_error_message;
use ubume_core::workspace::workspace_root::strip_verbatim_prefix;

ubume_core::string_enum! {
    /// Why a file operation failed.
    pub enum FsErrorCode {
        NotFound = "FS_NOT_FOUND",
        NotDirectory = "FS_NOT_DIRECTORY",
        NotText = "FS_NOT_TEXT",
        NotRegularFile = "FS_NOT_REGULAR_FILE",
        TooLarge = "FS_TOO_LARGE",
        PermissionDenied = "FS_PERMISSION_DENIED",
        SandboxDenied = "FS_SANDBOX_DENIED",
        IoError = "FS_IO_ERROR",
        StaleVersion = "FS_STALE_VERSION",
        NotObserved = "FS_NOT_OBSERVED",
        AmbiguousEdit = "FS_AMBIGUOUS_EDIT",
        EditNotFound = "FS_EDIT_NOT_FOUND",
        Aborted = "FS_ABORTED",
    }
}

/// A failed file operation: its message as the model may see it, and its kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsError {
    pub message: String,
    pub code: FsErrorCode,
}

impl FsError {
    pub fn new(code: FsErrorCode, message: impl Into<String>) -> FsError {
        FsError {
            message: message.into(),
            code,
        }
    }

    /// A failure of the system, worded as Node words it.
    pub fn io(error: &io::Error, syscall: &str, path: &str) -> FsError {
        FsError::new(
            FsErrorCode::IoError,
            path_error_message(error, syscall, path),
        )
    }
}

/// A file a tool was asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsTarget {
    /// The real path: every link resolved, also for a file that does not exist yet. Two names
    /// for one file have one key.
    pub key: String,
    /// The absolute path as it was asked for.
    pub display_path: String,
}

/// Identifies one state of a file. Any change to the file gives another version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsVersion(String);

/// What a session last saw of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    Present(FsVersion),
    Absent,
}

/// The state a write expects to find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteIntent {
    CreateIfAbsent,
    ReplaceIfVersion(FsVersion),
}

/// What one session has seen of each file. It lives as long as the session is open: a resumed
/// session has to read a file again before it may change it.
#[derive(Debug, Default)]
pub struct Observations(Mutex<HashMap<String, Observation>>);

impl Observations {
    fn get(&self, target: &FsTarget) -> Option<Observation> {
        let seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.get(&target.key).cloned()
    }

    /// Records what was found at `target`.
    pub fn observe(&self, target: &FsTarget, observation: Observation) {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.insert(target.key.clone(), observation);
    }

    /// What a write to `target` may do: replace the version last seen, or create a file where
    /// none was seen.
    pub fn write_intent(&self, target: &FsTarget) -> WriteIntent {
        match self.get(target) {
            Some(Observation::Present(version)) => WriteIntent::ReplaceIfVersion(version),
            Some(Observation::Absent) | None => WriteIntent::CreateIfAbsent,
        }
    }

    /// The version an edit of `target` starts from. A file nobody read cannot be edited.
    pub fn edit_version(&self, target: &FsTarget) -> Result<FsVersion, FsError> {
        let path = &target.display_path;
        match self.get(target) {
            Some(Observation::Present(version)) => Ok(version),
            Some(Observation::Absent) => Err(FsError::new(
                FsErrorCode::NotFound,
                format!("cannot edit \"{path}\": not found"),
            )),
            None => Err(FsError::new(
                FsErrorCode::NotObserved,
                format!("edit requires reading \"{path}\" first"),
            )),
        }
    }
}

/// `realpath`: `path` with every link resolved, without the prefix Windows adds.
pub fn real_path(path: &str) -> io::Result<String> {
    std::fs::canonicalize(path).map(|real| strip_verbatim_prefix(&real.to_string_lossy()))
}

/// Finds the file `path` names, from the folder `cwd`. For a file that does not exist, the
/// nearest folder that does is resolved and the rest is added to it, so the key is the same
/// before and after the file is created.
pub fn resolve(host: &Host, cwd: &str, path: &str) -> Result<FsTarget, FsError> {
    if ubume_text::js::trim(path).is_empty() {
        return Err(FsError::new(
            FsErrorCode::NotFound,
            "file_path must be a non-empty string",
        ));
    }
    let flavor = host.flavor();
    let display_path = flavor.resolve(cwd, &[path]);
    let not_a_directory = || {
        FsError::new(
            FsErrorCode::NotFound,
            format!("cannot resolve \"{display_path}\": a parent path segment is not a directory"),
        )
    };
    let mut existing = display_path.clone();
    let mut missing: Vec<String> = Vec::new();
    let key = loop {
        match real_path(&existing) {
            Ok(real) if missing.is_empty() => break real,
            Ok(real) => {
                // Unix reports a file used as a folder itself; Windows calls it missing.
                if !Path::new(&real).is_dir() {
                    return Err(not_a_directory());
                }
                let mut parts = vec![real.as_str()];
                parts.extend(missing.iter().rev().map(String::as_str));
                break flavor.join(&parts);
            }
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                return Err(not_a_directory());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let parent = flavor.dirname(&existing).to_string();
                if parent == existing {
                    break display_path.clone();
                }
                missing.push(flavor.basename(&existing, None).to_string());
                existing = parent;
            }
            Err(error) => return Err(FsError::io(&error, "realpath", &existing)),
        }
    };
    Ok(FsTarget { key, display_path })
}

/// The version of the file at `path`, following links; `None` when nothing is there.
pub fn version_of(path: &str) -> Result<Option<FsVersion>, FsError> {
    match std::fs::metadata(path) {
        Ok(metadata) => sys::version(Path::new(path), &metadata)
            .map(|version| Some(FsVersion(version)))
            .map_err(|error| FsError::io(&error, "stat", path)),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(FsError::io(&error, "stat", path)),
    }
}

/// Whether `error` says that a path leads nowhere.
fn is_missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> (tempfile::TempDir, String) {
        let folder = tempfile::tempdir().unwrap();
        let real = real_path(&folder.path().to_string_lossy()).unwrap();
        (folder, real)
    }

    #[test]
    fn a_missing_file_has_the_key_it_will_have_once_it_exists() {
        let host = Host::current();
        let (_keep, root) = folder();
        let before = resolve(&host, &root, "new/deep/file.txt").unwrap();
        std::fs::create_dir_all(Path::new(&root).join("new/deep")).unwrap();
        std::fs::write(Path::new(&root).join("new/deep/file.txt"), "x").unwrap();
        let after = resolve(&host, &root, "new/deep/file.txt").unwrap();
        assert_eq!(before, after);
        assert_eq!(before.key, host.join(&[&root, "new", "deep", "file.txt"]));
    }

    #[test]
    fn an_empty_path_and_a_file_used_as_a_folder_are_refused() {
        let host = Host::current();
        let (_keep, root) = folder();
        std::fs::write(Path::new(&root).join("file"), "x").unwrap();
        assert_eq!(
            resolve(&host, &root, " ").unwrap_err().message,
            "file_path must be a non-empty string"
        );
        let error = resolve(&host, &root, "file/child").unwrap_err();
        assert_eq!(error.code, FsErrorCode::NotFound);
        assert!(
            error
                .message
                .ends_with("a parent path segment is not a directory"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_changed_file_has_another_version() {
        let (_keep, root) = folder();
        let path = Path::new(&root).join("file").to_string_lossy().into_owned();
        assert_eq!(version_of(&path).unwrap(), None);
        std::fs::write(&path, "one").unwrap();
        let first = version_of(&path).unwrap().unwrap();
        assert_eq!(version_of(&path).unwrap().unwrap(), first);
        std::fs::write(&path, "three").unwrap();
        assert_ne!(version_of(&path).unwrap().unwrap(), first);
    }

    #[test]
    fn a_session_may_only_change_what_it_has_seen() {
        let target = FsTarget {
            key: "/real/a".into(),
            display_path: "/a".into(),
        };
        let seen = Observations::default();
        assert_eq!(seen.write_intent(&target), WriteIntent::CreateIfAbsent);
        assert_eq!(
            seen.edit_version(&target).unwrap_err().message,
            "edit requires reading \"/a\" first"
        );
        seen.observe(&target, Observation::Absent);
        assert_eq!(seen.write_intent(&target), WriteIntent::CreateIfAbsent);
        assert_eq!(
            seen.edit_version(&target).unwrap_err().message,
            "cannot edit \"/a\": not found"
        );
        let version = FsVersion("1".into());
        seen.observe(&target, Observation::Present(version.clone()));
        assert_eq!(
            seen.write_intent(&target),
            WriteIntent::ReplaceIfVersion(version.clone())
        );
        assert_eq!(seen.edit_version(&target).unwrap(), version);
    }
}
