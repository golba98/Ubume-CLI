//! The checkpoint store: capturing exact file bytes, previewing a restore, and applying it
//! under a journal that a crash leaves behind for recovery.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, SystemTime};

use regex::Regex;
use sha2::{Digest, Sha256};
use ubume_json::Value;

use super::patch::create_two_files_patch;
use super::sys;
use super::{CheckpointFile, FileBoundary, FileCheckpoint, RestoreOperation};
use crate::clock::{Clock, SystemClock};
use crate::host::Host;
use crate::path::Flavor;
use crate::process::command_runner::{CommandSpec, CommandStatus, run_command_to_completion};
use crate::provider_runtime::failures::js_string_to_number;
use crate::shared::github_diagnostics::SAFE_GIT_FLAGS;
use crate::workspace::app_data::resolve_ubume_workspace_data_dir;
use crate::workspace::conversation_store::json_error::parse_json;
use crate::workspace::workspace_files::{
    ContainedFileResolver, FILE_TEXT_LIMIT, contained_file, list_workspace_files_with,
    node_fs_error, node_read_file_error,
};

/// The most bytes one boundary captures.
const BOUNDARY_LIMIT: usize = 64 * FILE_TEXT_LIMIT;
/// The most bytes the blob store of one conversation holds.
const STORE_LIMIT: usize = 256 * FILE_TEXT_LIMIT;
/// Files read before limits are applied to them in listing order.
const CAPTURE_BATCH: usize = 32;
/// What a patch says when the diff ran out of time.
const TOO_COMPLEX: &str = "Diff too complex to display within the time limit.";

/// How long Git may take to say whether it lists a file.
const LIST_LIMIT_MS: f64 = 2000.0;
/// File times are coarser than the clock on some systems.
const TIME_GRAIN: Duration = Duration::from_millis(20);

static CONVERSATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^chat_[A-Za-z0-9-]+$").expect("a valid pattern"));
static HASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-f0-9]{64}$").expect("a valid pattern"));

/// A failure with the message the reference shows, remembering whether it was a missing file.
#[derive(Debug)]
struct Failure {
    message: String,
    missing: bool,
}

impl From<String> for Failure {
    fn from(message: String) -> Failure {
        Failure {
            missing: message.starts_with("ENOENT:"),
            message,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Failure {
        Failure::from(message.to_string())
    }
}

fn fs_failure(error: &io::Error, syscall: &str, path: &str) -> Failure {
    Failure {
        message: node_fs_error(error, syscall, path, None),
        missing: error.kind() == io::ErrorKind::NotFound,
    }
}

fn read_failure(error: &io::Error, path: &str) -> Failure {
    Failure {
        message: node_read_file_error(error, path),
        missing: error.kind() == io::ErrorKind::NotFound,
    }
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether two remembered files are the same: equal hash and equal mode, both absent counting
/// as the same.
fn same(left: Option<&CheckpointFile>, right: Option<&CheckpointFile>) -> bool {
    left.map(|file| &file.hash) == right.map(|file| &file.hash)
        && left.map(|file| file.mode) == right.map(|file| file.mode)
}

fn file_at<'a>(boundary: &'a FileBoundary, path: &str) -> Option<&'a CheckpointFile> {
    boundary.files.get(path)
}

/// Puts the keys of a file map in the order a JavaScript object lists them: array-index keys
/// ascending first, then the rest in insertion order.
fn javascript_key_order(files: &mut indexmap::IndexMap<String, CheckpointFile>) {
    let index = |key: &str| -> Option<u32> {
        ubume_json::is_array_index_key(key)
            .then(|| key.parse::<u32>().ok())
            .flatten()
    };
    if !files.keys().any(|key| index(key).is_some()) {
        return;
    }
    let entries: Vec<(String, CheckpointFile)> = files.drain(..).collect();
    let (mut indexed, named): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|(key, _)| index(key).is_some());
    indexed.sort_by_key(|(key, _)| index(key));
    files.extend(indexed);
    files.extend(named);
}

/// One listed path, read and checked, before any limit is applied.
enum Candidate {
    File {
        path: String,
        bytes: Vec<u8>,
        hash: String,
        mode: u32,
        stored: bool,
    },
    Skip(String),
    Absent,
    Error(String),
}

/// A point in a restore at which a test can stop it, as a failing write or a killed process
/// would.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreStep {
    /// Every operation was checked against the files and the blobs.
    Verified,
    /// The journal was written to its temporary name.
    JournalWritten,
    /// The journal was renamed into place; from here a failure rolls back.
    JournalCommitted,
    /// Operation `index` is about to be checked and applied.
    BeforeOperation(usize),
    /// Operation `index` wrote its file under a temporary name.
    TemporaryWritten(usize),
    /// Operation `index` renamed its temporary file over the target.
    Renamed(usize),
    /// Operation `index` is complete.
    Applied(usize),
    /// Every operation was applied; the journal is about to be removed.
    Finished,
}

/// How a test stops a restore at a [`RestoreStep`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreInterruption {
    /// The step fails with this message, as a write error would: once the journal is in
    /// place the restore rolls back.
    Fail(String),
    /// The process dies: nothing more happens, the journal stays for the next recovery.
    Crash,
}

/// What a restore observer is called with: each step, answered with whether to go on.
pub type RestoreObserver<'a> = dyn FnMut(RestoreStep) -> Result<(), RestoreInterruption> + 'a;

/// Exact byte snapshots of a workspace's files for one conversation, kept apart from the
/// display-only activity tracking.
pub struct CheckpointStore {
    /// The workspace whose files are captured.
    pub workspace: String,
    /// Where this conversation's blobs and restore journal live.
    pub directory: String,
    flavor: Flavor,
    git: Option<String>,
    clock: Arc<dyn Clock>,
    host: Host,
    /// When the first capture of this store began.
    captured: OnceLock<SystemTime>,
}

impl std::fmt::Debug for CheckpointStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CheckpointStore")
            .field("workspace", &self.workspace)
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

impl CheckpointStore {
    /// The store of conversation `conversation_id` (`chat_…`), under `data_root` or else the
    /// workspace's data folder.
    pub fn new(
        host: &Host,
        workspace: &str,
        conversation_id: &str,
        data_root: Option<&str>,
    ) -> Result<CheckpointStore, String> {
        if !CONVERSATION.is_match(conversation_id) {
            return Err("Invalid checkpoint conversation.".to_string());
        }
        let root = match data_root {
            Some(root) => root.to_string(),
            None => resolve_ubume_workspace_data_dir(host, workspace, false),
        };
        Ok(CheckpointStore {
            workspace: workspace.to_string(),
            directory: host.join(&[&root, "checkpoints", conversation_id]),
            flavor: host.flavor(),
            git: Some("git".to_string()),
            clock: Arc::new(SystemClock),
            host: host.clone(),
            captured: OnceLock::new(),
        })
    }

    /// The Git executable asked for the file list (`None` walks the folder instead).
    pub fn with_git(mut self, git: Option<&str>) -> CheckpointStore {
        self.git = git.map(str::to_string);
        self
    }

    /// The clock that times diffs.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> CheckpointStore {
        self.clock = clock;
        self
    }

    fn join(&self, parts: &[&str]) -> String {
        self.flavor.join(parts)
    }

    fn blob(&self, hash: &str) -> Result<String, Failure> {
        if !HASH.is_match(hash) {
            return Err("Invalid checkpoint hash.".into());
        }
        Ok(self.join(&[&self.directory, "blobs", hash]))
    }

    /// The verified bytes of a remembered file.
    fn bytes(&self, file: &CheckpointFile) -> Result<Vec<u8>, Failure> {
        let path = self.blob(&file.hash)?;
        let bytes = fs::read(&path).map_err(|error| read_failure(&error, &path))?;
        if digest(&bytes) != file.hash {
            return Err("Checkpoint content is corrupt.".into());
        }
        Ok(bytes)
    }

    fn save_bytes(&self, bytes: &[u8], hash: &str) -> Result<(), Failure> {
        let blobs = self.join(&[&self.directory, "blobs"]);
        crate::config::atomic_file::create_private_dir_all(Path::new(&blobs))
            .map_err(|error| fs_failure(&error, "mkdir", &blobs))?;
        let path = self.blob(hash)?;
        match sys::create_file(Path::new(&path), 0o600, true) {
            Ok(mut file) => file
                .write_all(bytes)
                .map_err(|error| fs_failure(&error, "write", &path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(fs_failure(&error, "open", &path)),
        }
    }

    /// Captures the exact bytes and permission bits of every listed text file within the
    /// boundary and store limits. Skipped paths are listed, and the boundary is marked
    /// incomplete when a file could not be read or did not fit.
    pub fn capture(&self) -> Result<FileBoundary, String> {
        self.captured.get_or_init(SystemTime::now);
        let mut boundary = FileBoundary {
            files: indexmap::IndexMap::new(),
            complete: true,
            skipped: Vec::new(),
        };
        let mut size = 0usize;
        let mut stored = self.stored_bytes().map_err(|failure| failure.message)?;
        let mut contained = ContainedFileResolver::new(&self.workspace, self.flavor);
        let mut written: HashSet<String> = HashSet::new();
        let paths = list_workspace_files_with(&self.workspace, self.git.as_deref(), self.flavor)?;
        for batch in paths.chunks(CAPTURE_BATCH) {
            let candidates: Vec<Candidate> = batch
                .iter()
                .map(|path| self.inspect(&mut contained, path))
                .collect();
            for candidate in candidates {
                let (path, bytes, hash, mode, exists) = match candidate {
                    Candidate::Absent => continue,
                    Candidate::Skip(path) => {
                        boundary.skipped.push(path);
                        continue;
                    }
                    Candidate::Error(path) => {
                        boundary.complete = false;
                        boundary.skipped.push(path);
                        continue;
                    }
                    Candidate::File {
                        path,
                        bytes,
                        hash,
                        mode,
                        stored,
                    } => {
                        let exists = stored || written.contains(&hash);
                        (path, bytes, hash, mode, exists)
                    }
                };
                size += bytes.len();
                if size > BOUNDARY_LIMIT || (!exists && stored + bytes.len() > STORE_LIMIT) {
                    boundary.complete = false;
                    boundary.skipped.push(path);
                    continue;
                }
                if !exists {
                    match self.save_bytes(&bytes, &hash) {
                        Ok(()) => {
                            written.insert(hash.clone());
                            stored += bytes.len();
                        }
                        Err(failure) if failure.missing => continue,
                        Err(_) => {
                            boundary.complete = false;
                            boundary.skipped.push(path);
                            continue;
                        }
                    }
                }
                boundary.files.insert(
                    path,
                    CheckpointFile {
                        hash,
                        mode: u64::from(mode),
                    },
                );
            }
        }
        javascript_key_order(&mut boundary.files);
        Ok(boundary)
    }

    /// The total size of the stored blobs, counted against the store limit.
    fn stored_bytes(&self) -> Result<usize, Failure> {
        let directory = self.join(&[&self.directory, "blobs"]);
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(fs_failure(&error, "scandir", &directory)),
        };
        let mut total = 0usize;
        for entry in entries {
            let entry = entry.map_err(|error| fs_failure(&error, "scandir", &directory))?;
            let path = self.join(&[&directory, &entry.file_name().to_string_lossy()]);
            match fs::symlink_metadata(&path) {
                Ok(metadata) => total += metadata.len() as usize,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(fs_failure(&error, "lstat", &path)),
            }
        }
        Ok(total)
    }

    /// Reads and checks one listed path.
    fn inspect(&self, contained: &mut ContainedFileResolver, path: &str) -> Candidate {
        let mut attempt = || -> Result<Candidate, Failure> {
            let absolute = contained.resolve(path).map_err(Failure::from)?;
            let metadata = fs::symlink_metadata(&absolute)
                .map_err(|error| fs_failure(&error, "lstat", &absolute))?;
            if !metadata.is_file() || metadata.len() > FILE_TEXT_LIMIT as u64 {
                return Ok(Candidate::Skip(path.to_string()));
            }
            let bytes = fs::read(&absolute).map_err(|error| read_failure(&error, &absolute))?;
            if bytes.len() > FILE_TEXT_LIMIT
                || bytes.contains(&0)
                || std::str::from_utf8(&bytes).is_err()
            {
                return Ok(Candidate::Skip(path.to_string()));
            }
            let hash = digest(&bytes);
            let stored = self
                .blob(&hash)
                .ok()
                .is_some_and(|blob| fs::symlink_metadata(blob).is_ok());
            Ok(Candidate::File {
                path: path.to_string(),
                bytes,
                hash,
                mode: sys::mode_bits(&metadata),
                stored,
            })
        };
        match attempt() {
            Ok(candidate) => candidate,
            Err(failure) if failure.missing => Candidate::Absent,
            Err(_) => Candidate::Error(path.to_string()),
        }
    }

    /// What one path held at a boundary: `Some(Some(text))`, `Some(None)` when there was no
    /// such file, and `None` when the boundary does not say: the file was too large, not text
    /// or not captured, or it is one a capture leaves out. `walked` keeps the listing of a
    /// folder without Git from one path to the next.
    pub fn content_at(
        &self,
        boundary: &FileBoundary,
        path: &str,
        walked: &mut Option<Vec<String>>,
    ) -> Option<Option<String>> {
        if let Some(file) = file_at(boundary, path) {
            let bytes = self.bytes(file).ok()?;
            return String::from_utf8(bytes).ok().map(Some);
        }
        // An incomplete boundary may have missed the file, as one not yet captured has.
        let absent = boundary.complete
            && !boundary.skipped.iter().any(|skipped| skipped == path)
            && self.lists(path, walked)
            && !self.older_than_capture(path);
        absent.then_some(None)
    }

    /// Whether a capture would list `path` as it is now. Ignored files, those of nested
    /// repositories and other spellings of a name are not listed, so a boundary without them
    /// does not mean they were not there.
    fn lists(&self, path: &str, walked: &mut Option<Vec<String>>) -> bool {
        if let Some(git) = &self.git {
            let listing = [
                "--literal-pathspecs",
                "-c",
                "core.quotepath=false",
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
                path,
            ];
            let spec = CommandSpec {
                executable: git.clone(),
                args: SAFE_GIT_FLAGS
                    .iter()
                    .chain(&listing)
                    .map(|arg| (*arg).to_string())
                    .collect(),
                cwd: self.workspace.clone(),
                timeout_ms: Some(LIST_LIMIT_MS),
                ..CommandSpec::default()
            };
            match run_command_to_completion(spec, &self.host) {
                // A name Git has to quote matches nothing, which is the safe answer.
                Ok(result) if result.status == CommandStatus::Completed => {
                    return result.stdout.lines().any(|file| file == path);
                }
                // The walk knows less than Git does, so it does not stand in for a slow one.
                Ok(result) if result.status == CommandStatus::Timeout => return false,
                _ => {}
            }
        }
        walked
            .get_or_insert_with(|| {
                list_workspace_files_with(&self.workspace, None, self.flavor).unwrap_or_default()
            })
            .iter()
            .any(|file| file == path)
    }

    /// Whether the file at `path` was made before the capture began: it was left out then,
    /// for being ignored, and is not new. Not every file system says when a file was made.
    fn older_than_capture(&self, path: &str) -> bool {
        let file = self.join(&[&self.workspace, path]);
        let made = fs::symlink_metadata(file).and_then(|metadata| metadata.created());
        match (made, self.captured.get()) {
            (Ok(made), Some(captured)) => made + TIME_GRAIN < *captured,
            _ => false,
        }
    }

    /// A unified diff of one path between two boundaries, built from verified blobs. Files
    /// are not touched. A diff that takes too long is replaced by a notice.
    pub fn patch(
        &self,
        before: &FileBoundary,
        after: &FileBoundary,
        path: &str,
    ) -> Result<String, String> {
        let left = match file_at(before, path) {
            Some(file) => self.bytes(file).map_err(|failure| failure.message)?,
            None => Vec::new(),
        };
        let right = match file_at(after, path) {
            Some(file) => self.bytes(file).map_err(|failure| failure.message)?,
            None => Vec::new(),
        };
        let clock = Arc::clone(&self.clock);
        Ok(create_two_files_patch(
            path,
            &String::from_utf8_lossy(&left),
            &String::from_utf8_lossy(&right),
            ("before", "after"),
            3,
            1000.0,
            &move || clock.instant(),
        )
        .unwrap_or_else(|| TOO_COMPLEX.to_string()))
    }

    /// The paths whose bytes or permission bits differ between two boundaries, sorted.
    pub fn changed(&self, before: &FileBoundary, after: &FileBoundary) -> Vec<String> {
        let mut paths: Vec<String> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for path in before.files.keys().chain(after.files.keys()) {
            if seen.insert(path.as_str()) && !same(file_at(before, path), file_at(after, path)) {
                paths.push(path.clone());
            }
        }
        paths.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        paths
    }

    /// The operations that rewind the files to before the first of `checkpoints`, checked
    /// against the files on disk and the blobs. Refuses superseded or incomplete history,
    /// paths that were not fully covered, and edits made between or after the turns.
    pub fn preview(&self, checkpoints: &[FileCheckpoint]) -> Result<Vec<RestoreOperation>, String> {
        if checkpoints
            .iter()
            .any(|point| point.recovery_invalidated == Some(true))
        {
            return Err(
                "File recovery is unavailable: a later restoration superseded this file history."
                    .to_string(),
            );
        }
        if checkpoints.is_empty()
            || checkpoints.iter().any(|point| {
                !point.before.complete || !point.after.as_ref().is_some_and(|after| after.complete)
            })
        {
            return Err(
                "File recovery is unavailable: a required checkpoint is incomplete.".to_string(),
            );
        }
        let mut targets: indexmap::IndexMap<String, RestoreOperation> = indexmap::IndexMap::new();
        for point in checkpoints {
            let Some(after) = point.after.as_ref() else {
                continue;
            };
            for path in self.changed(&point.before, after) {
                if point.before.skipped.contains(&path) || after.skipped.contains(&path) {
                    return Err(format!("File recovery has incomplete coverage for {path}."));
                }
                let previous = targets.get(&path);
                if let Some(previous) = previous
                    && !same(previous.current.as_ref(), file_at(&point.before, &path))
                {
                    return Err(format!(
                        "Manual edits between recorded turns conflict: {path}"
                    ));
                }
                let target = match previous {
                    Some(previous) => previous.target.clone(),
                    None => file_at(&point.before, &path).cloned(),
                };
                targets.insert(
                    path.clone(),
                    RestoreOperation {
                        path: path.clone(),
                        target,
                        current: file_at(after, &path).cloned(),
                    },
                );
            }
            for operation in targets.values() {
                if !same(operation.current.as_ref(), file_at(after, &operation.path)) {
                    return Err(format!("Unrecorded edits conflict: {}", operation.path));
                }
            }
        }
        let operations: Vec<RestoreOperation> = targets
            .into_values()
            .filter(|operation| !same(operation.target.as_ref(), operation.current.as_ref()))
            .collect();
        self.verify(&operations)
            .map_err(|failure| failure.message)?;
        for operation in &operations {
            if let Some(target) = &operation.target {
                self.bytes(target).map_err(|failure| failure.message)?;
            }
        }
        Ok(operations)
    }

    /// The file at a project path as it is now; `None` when there is none.
    fn current(&self, path: &str) -> Result<Option<CheckpointFile>, Failure> {
        let absolute = contained_file(&self.workspace, path, self.flavor).map_err(|message| {
            // Only a missing file counts as absent; resolving the path must succeed.
            Failure {
                message,
                missing: false,
            }
        })?;
        let metadata = match fs::symlink_metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(fs_failure(&error, "lstat", &absolute)),
        };
        if !metadata.is_file() {
            return Err(format!("Unsupported restore target: {path}").into());
        }
        let bytes = match fs::read(&absolute) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(read_failure(&error, &absolute)),
        };
        Ok(Some(CheckpointFile {
            hash: digest(&bytes),
            mode: u64::from(sys::mode_bits(&metadata)),
        }))
    }

    fn verify(&self, operations: &[RestoreOperation]) -> Result<(), Failure> {
        for operation in operations {
            if !same(
                self.current(&operation.path)?.as_ref(),
                operation.current.as_ref(),
            ) {
                return Err(
                    format!("Later edits conflict with recovery: {}", operation.path).into(),
                );
            }
        }
        Ok(())
    }

    /// Makes the file at `path` what `target` remembers, or removes it.
    fn apply(
        &self,
        path: &str,
        target: Option<Target<'_>>,
        index: usize,
        observe: &mut RestoreObserver<'_>,
    ) -> Result<(), Stop> {
        let absolute = contained_file(&self.workspace, path, self.flavor).map_err(Stop::Failed)?;
        let Some(target) = target else {
            return match fs::remove_file(&absolute) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(Stop::Failed(
                    node_fs_error(&error, "unlink", &absolute, None),
                )),
                _ => Ok(()),
            };
        };
        let bytes = target.bytes(self).map_err(Stop::Failed)?;
        let parent = self.flavor.dirname(&absolute).to_string();
        fs::create_dir_all(&parent)
            .map_err(|error| Stop::Failed(node_fs_error(&error, "mkdir", &parent, None)))?;
        let temporary = format!("{absolute}.ubume-restore-{}", uuid::Uuid::new_v4());
        let result = (|| -> Result<(), Stop> {
            // Only the permission bits are kept, so a journal cannot ask for anything else, and
            // the bits are set on the temporary file before it takes the file's place.
            let safe_mode = target.safe_mode();
            let mut file = sys::create_file(Path::new(&temporary), safe_mode, true)
                .map_err(|error| Stop::Failed(node_fs_error(&error, "open", &temporary, None)))?;
            file.write_all(&bytes)
                .map_err(|error| Stop::Failed(node_fs_error(&error, "write", &temporary, None)))?;
            drop(file);
            sys::set_mode(Path::new(&temporary), safe_mode)
                .map_err(|error| Stop::Failed(node_fs_error(&error, "chmod", &temporary, None)))?;
            observe(RestoreStep::TemporaryWritten(index)).map_err(Stop::from)?;
            fs::rename(&temporary, &absolute).map_err(|error| {
                Stop::Failed(node_fs_error(&error, "rename", &temporary, Some(&absolute)))
            })?;
            observe(RestoreStep::Renamed(index)).map_err(Stop::from)?;
            Ok(())
        })();
        if !matches!(result, Err(Stop::Crashed)) {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    /// Restores files as `operations` say, after checking them again. The operations are
    /// journaled before any file changes; a failure rolls back what was done, and a journal
    /// left by a crash blocks later workspace execution until [`CheckpointStore::recover`]
    /// resolves it.
    pub fn restore(&self, operations: &[RestoreOperation]) -> Result<(), String> {
        self.restore_observed(operations, &mut |_| Ok(()))
    }

    /// [`CheckpointStore::restore`], calling `observe` at every step so a test can make a
    /// step fail or simulate a crash there.
    pub fn restore_observed(
        &self,
        operations: &[RestoreOperation],
        observe: &mut RestoreObserver<'_>,
    ) -> Result<(), String> {
        let unrecovered = |stop: Stop| match stop {
            Stop::Failed(message) => message,
            Stop::Crashed => CRASHED.to_string(),
        };
        self.verify(operations).map_err(|failure| failure.message)?;
        for operation in operations {
            if let Some(current) = &operation.current {
                self.bytes(current).map_err(|failure| failure.message)?;
            }
            if let Some(target) = &operation.target {
                self.bytes(target).map_err(|failure| failure.message)?;
            }
        }
        observe(RestoreStep::Verified)
            .map_err(Stop::from)
            .map_err(unrecovered)?;
        crate::config::atomic_file::create_private_dir_all(Path::new(&self.directory))
            .map_err(|error| node_fs_error(&error, "mkdir", &self.directory, None))?;
        let journal = self.join(&[&self.directory, "restore.json"]);
        let temporary = format!("{journal}.{}.tmp", uuid::Uuid::new_v4());
        let written = (|| -> Result<(), Stop> {
            let mut file = sys::create_file(Path::new(&temporary), 0o600, true)
                .map_err(|error| Stop::Failed(node_fs_error(&error, "open", &temporary, None)))?;
            file.write_all(journal_text(operations).as_bytes())
                .map_err(|error| Stop::Failed(node_fs_error(&error, "write", &temporary, None)))?;
            drop(file);
            sys::set_mode(Path::new(&temporary), 0o600)
                .map_err(|error| Stop::Failed(node_fs_error(&error, "chmod", &temporary, None)))?;
            observe(RestoreStep::JournalWritten)?;
            fs::rename(&temporary, &journal).map_err(|error| {
                Stop::Failed(node_fs_error(&error, "rename", &temporary, Some(&journal)))
            })
        })();
        if !matches!(written, Err(Stop::Crashed)) {
            let _ = fs::remove_file(&temporary);
        }
        written.map_err(unrecovered)?;
        let applied = (|| -> Result<(), Stop> {
            observe(RestoreStep::JournalCommitted)?;
            for (index, operation) in operations.iter().enumerate() {
                observe(RestoreStep::BeforeOperation(index))?;
                self.verify(std::slice::from_ref(operation))
                    .map_err(|failure| Stop::Failed(failure.message))?;
                let target = operation.target.as_ref().map(Target::Typed);
                self.apply(&operation.path, target, index, observe)?;
                observe(RestoreStep::Applied(index))?;
            }
            observe(RestoreStep::Finished)?;
            fs::remove_file(&journal)
                .map_err(|error| Stop::Failed(node_fs_error(&error, "unlink", &journal, None)))
        })();
        match applied {
            Ok(()) => Ok(()),
            Err(Stop::Crashed) => Err(CRASHED.to_string()),
            Err(Stop::Failed(message)) => {
                self.recover()?;
                Err(message)
            }
        }
    }

    /// Rolls back a restore interrupted by a crash. Every path in the journal is checked before
    /// any file changes, and edits made since stop it without overwriting them. Returns whether
    /// there was a journal.
    pub fn recover(&self) -> Result<bool, String> {
        let journal = self.join(&[&self.directory, "restore.json"]);
        let text = match fs::read(&journal) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(node_read_file_error(&error, &journal)),
        };
        let value = parse_json(&text)?;
        if value.is_null() {
            return Err("null is not an object (evaluating 'value.version')".to_string());
        }
        let operations = match value.get("operations") {
            Some(Value::Array(operations))
                if value.get("version").and_then(Value::as_f64) == Some(1.0) =>
            {
                operations
            }
            _ => return Err("Invalid recovery journal.".to_string()),
        };
        let mut checked: Vec<JournalOperation<'_>> = Vec::new();
        for operation in operations {
            let path = match operation.get("path") {
                Some(Value::String(path)) if truthy(operation) => path,
                _ => return Err("Invalid recovery operation.".to_string()),
            };
            let operation = JournalOperation {
                path,
                current: operation.get("current"),
                target: operation.get("target"),
            };
            let current = self.current(path).map_err(|failure| failure.message)?;
            if !same_loose(current.as_ref(), operation.current)
                && !same_loose(current.as_ref(), operation.target)
            {
                return Err(format!(
                    "Recovery journal conflicts with later edits: {path}"
                ));
            }
            if let Some(remembered) = operation.current.filter(|value| truthy(value)) {
                self.loose_bytes(remembered)?;
            }
            checked.push(operation);
        }
        for operation in checked.iter().rev() {
            let current = self
                .current(operation.path)
                .map_err(|failure| failure.message)?;
            if same_loose(current.as_ref(), operation.current) {
                continue;
            }
            if !same_loose(current.as_ref(), operation.target) {
                return Err(format!(
                    "Recovery journal conflicts with later edits: {}",
                    operation.path
                ));
            }
            let restored = operation
                .current
                .filter(|value| truthy(value))
                .map(Target::Loose);
            self.apply(operation.path, restored, 0, &mut |_| Ok(()))
                .map_err(|stop| match stop {
                    Stop::Failed(message) => message,
                    Stop::Crashed => CRASHED.to_string(),
                })?;
        }
        fs::remove_file(&journal)
            .map_err(|error| node_fs_error(&error, "unlink", &journal, None))?;
        Ok(true)
    }

    /// Checks a journal's remembered file as `bytes` does, whatever its JSON shape.
    fn loose_bytes(&self, remembered: &Value) -> Result<Vec<u8>, String> {
        let hash = js_string(remembered.get("hash"));
        let path = self.blob(&hash).map_err(|failure| failure.message)?;
        let bytes = fs::read(&path).map_err(|error| node_read_file_error(&error, &path))?;
        if remembered.get("hash").and_then(Value::as_str) != Some(digest(&bytes).as_str()) {
            return Err("Checkpoint content is corrupt.".to_string());
        }
        Ok(bytes)
    }
}

const CRASHED: &str = "The restore was interrupted.";

/// What a file to restore says about its bytes and permission bits: a captured file, or
/// whatever a recovery journal holds.
#[derive(Clone, Copy)]
enum Target<'a> {
    Typed(&'a CheckpointFile),
    Loose(&'a Value),
}

impl Target<'_> {
    fn bytes(&self, store: &CheckpointStore) -> Result<Vec<u8>, String> {
        match self {
            Target::Typed(file) => store.bytes(file).map_err(|failure| failure.message),
            Target::Loose(value) => store.loose_bytes(value),
        }
    }

    /// The permission bits to give the file: `mode & 0o777` as JavaScript computes it, so a
    /// remembered mode of any JSON type (a journal can hold anything) becomes a number first.
    fn safe_mode(&self) -> u32 {
        match self {
            Target::Typed(file) => (file.mode & 0o777) as u32,
            Target::Loose(value) => {
                let mode = value.as_object().and_then(|object| object.get("mode"));
                (js_int32(js_number(mode)) & 0o777) as u32
            }
        }
    }
}

/// `Number(value)` for a JSON value, `undefined` included.
fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => js_string_to_number(text),
        Some(other) => js_string_to_number(&js_string(Some(other))),
    }
}

/// `ToInt32` as the operand of a bitwise operator: truncate, wrap modulo 2^32.
fn js_int32(number: f64) -> i32 {
    if !number.is_finite() {
        return 0;
    }
    number.trunc().rem_euclid(4_294_967_296.0) as u32 as i32
}

/// Why a step of a restore stopped.
enum Stop {
    Failed(String),
    Crashed,
}

impl From<RestoreInterruption> for Stop {
    fn from(interruption: RestoreInterruption) -> Stop {
        match interruption {
            RestoreInterruption::Fail(message) => Stop::Failed(message),
            RestoreInterruption::Crash => Stop::Crashed,
        }
    }
}

/// One journal entry as written, whatever shape its remembered files have.
struct JournalOperation<'a> {
    path: &'a str,
    current: Option<&'a Value>,
    target: Option<&'a Value>,
}

/// JavaScript truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

/// `String(value)` for a JSON value, `undefined` included.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => {
            ubume_text::js::number_to_string(number.as_f64().unwrap_or(f64::NAN))
        }
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// `same(file, remembered)` where the remembered file is whatever the journal holds: the
/// `hash` and `mode` read from it are compared with JavaScript's strict equality.
fn same_loose(file: Option<&CheckpointFile>, remembered: Option<&Value>) -> bool {
    let field = |key: &str| remembered.and_then(|value| value.as_object()?.get(key));
    let hash_equal = match (file, field("hash")) {
        (None, None) => true,
        (Some(file), Some(Value::String(hash))) => &file.hash == hash,
        _ => false,
    };
    let mode_equal = match (file, field("mode")) {
        (None, None) => true,
        (Some(file), Some(Value::Number(mode))) => mode.as_f64() == Some(file.mode as f64),
        _ => false,
    };
    hash_equal && mode_equal
}

/// The journal as the reference writes it: compact JSON, each operation keyed `path`, then
/// `target` and `current` when present.
fn journal_text(operations: &[RestoreOperation]) -> String {
    let file = |file: &CheckpointFile| ubume_json::json!({ "hash": file.hash, "mode": file.mode });
    let operations: Vec<Value> = operations
        .iter()
        .map(|operation| {
            let mut entry = ubume_json::Object::new();
            entry.insert("path".into(), Value::String(operation.path.clone()));
            if let Some(target) = &operation.target {
                entry.insert("target".into(), file(target));
            }
            if let Some(current) = &operation.current {
                entry.insert("current".into(), file(current));
            }
            Value::Object(entry)
        })
        .collect();
    ubume_json::stringify(&ubume_json::json!({ "version": 1, "operations": operations }))
}

/// The conversations of a workspace with an interrupted restore journal, sorted. Such a
/// journal must be recovered before anything else writes to the workspace.
pub fn pending_file_recoveries(host: &Host, workspace: &str) -> Result<Vec<String>, String> {
    let root = host.join(&[
        &resolve_ubume_workspace_data_dir(host, workspace, true),
        "checkpoints",
    ]);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(node_fs_error(&error, "scandir", &root, None)),
    };
    let mut pending = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| node_fs_error(&error, "scandir", &root, None))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) || !CONVERSATION.is_match(&name) {
            continue;
        }
        let journal = host.join(&[&root, &name, "restore.json"]);
        match fs::symlink_metadata(&journal) {
            Ok(_) => pending.push(name),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(node_fs_error(&error, "lstat", &journal, None)),
        }
    }
    pending.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    Ok(pending)
}

/// Refuses workspace execution while another conversation has an interrupted restore; the
/// conversation being recovered may name itself to be let through.
pub fn assert_file_recovery_ready(
    host: &Host,
    workspace: &str,
    recovering_session: Option<&str>,
) -> Result<(), String> {
    let pending: Vec<String> = pending_file_recoveries(host, workspace)?
        .into_iter()
        .filter(|id| Some(id.as_str()) != recovering_session)
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Pending file recovery blocks workspace execution. Resume {} to recover the interrupted \
         transaction first.",
        pending.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_lists_index_keys_first() {
        let mut files = indexmap::IndexMap::new();
        for key in ["b", "10", "a", "2", "01", "4294967295"] {
            files.insert(
                key.to_string(),
                CheckpointFile {
                    hash: String::new(),
                    mode: 0,
                },
            );
        }
        javascript_key_order(&mut files);
        let keys: Vec<&str> = files.keys().map(String::as_str).collect();
        assert_eq!(keys, ["2", "10", "b", "a", "01", "4294967295"]);
    }

    #[test]
    fn journal_entries_name_the_target_before_the_current_file() {
        let file = |hash: &str| CheckpointFile {
            hash: hash.to_string(),
            mode: 420,
        };
        let text = journal_text(&[
            RestoreOperation {
                path: "a".into(),
                current: Some(file("c")),
                target: Some(file("t")),
            },
            RestoreOperation {
                path: "b".into(),
                current: None,
                target: Some(file("t")),
            },
        ]);
        assert_eq!(
            text,
            r#"{"version":1,"operations":[{"path":"a","target":{"hash":"t","mode":420},"current":{"hash":"c","mode":420}},{"path":"b","target":{"hash":"t","mode":420}}]}"#
        );
    }

    #[test]
    fn loose_journal_files_compare_as_javascript_does() {
        let file = CheckpointFile {
            hash: "h".into(),
            mode: 420,
        };
        let value = |text: &str| ubume_json::parse(text).unwrap();
        assert!(same_loose(
            Some(&file),
            Some(&value(r#"{"hash":"h","mode":420}"#))
        ));
        assert!(!same_loose(
            Some(&file),
            Some(&value(r#"{"hash":"h","mode":"420"}"#))
        ));
        assert!(same_loose(None, None));
        assert!(same_loose(None, Some(&value("{}"))));
        assert!(same_loose(None, Some(&value("null"))));
        assert!(same_loose(None, Some(&value("\"x\""))));
        assert!(!same_loose(None, Some(&value(r#"{"hash":null}"#))));
        assert_eq!(js_string(Some(&value(r#"["ab",null]"#))), "ab,");
        assert!(!truthy(&value("0")) && truthy(&value("[]")) && !truthy(&value("\"\"")));
    }

    #[test]
    fn a_remembered_mode_keeps_only_permission_bits_as_javascript_computes_them() {
        let mode = |json: &str| {
            let value = parse_json(&format!(r#"{{"mode":{json}}}"#)).unwrap();
            Target::Loose(&value).safe_mode()
        };
        assert_eq!(mode("2541"), 0o755);
        assert_eq!(mode("-1"), 0o777);
        assert_eq!(mode("4294967296"), 0);
        assert_eq!(mode("1.9"), 1);
        assert_eq!(mode(r#""644""#), 0o204);
        assert_eq!(mode(r#""0x1ff""#), 0o777);
        assert_eq!(mode(r#"[5]"#), 5);
        assert_eq!(mode("true"), 1);
        assert_eq!(mode("null"), 0);
        assert_eq!(mode(r#""abc""#), 0);
        let none = parse_json("{}").unwrap();
        assert_eq!(Target::Loose(&none).safe_mode(), 0);
        let typed = CheckpointFile {
            hash: String::new(),
            mode: 0o4755,
        };
        assert_eq!(Target::Typed(&typed).safe_mode(), 0o755);
    }
}
