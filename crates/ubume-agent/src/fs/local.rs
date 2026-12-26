//! Reads and writes files on the disk. Reference: `dsh-fs-local`.
//!
//! Every write goes through [`super::fence::writable_target`] and uses the target it returns.
//! A file is never opened for writing and a link at a key is never followed: new content goes to
//! a temporary file beside it, which is then hard linked or renamed into place.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use ubume_core::node_error::path_error_message;
use ubume_core::{CancelToken, Host};

use super::{
    FsError, FsErrorCode, FsTarget, FsVersion, WriteIntent, fence, is_missing, resolve, sys,
    version_of,
};
use crate::sandbox::SandboxPolicy;

/// How much of a file is looked at to decide that it is binary.
const BINARY_SAMPLE_BYTES: usize = 8192;
/// A file at or above this size gets no diff.
const DIFF_BASIS_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// The longest string the reference's runtime can hold, so no larger file is taken into memory.
const MAX_TEXT_BYTES: u64 = 0x1fff_ffe8;
const BYTE_ORDER_MARK: &str = "\u{feff}";

/// What stands at a path, following links.
pub struct Probe {
    pub version: FsVersion,
    pub is_file: bool,
    pub is_dir: bool,
    pub size: u64,
    /// The permissions a replacement keeps.
    permissions: fs::Permissions,
}

/// One entry of a folder.
pub struct Entry {
    pub name: String,
    pub target: FsTarget,
    pub is_file: bool,
    pub is_dir: bool,
}

/// What a write did.
pub(crate) struct Written {
    pub version: FsVersion,
    pub created: bool,
    /// The text that was there, with `\n` line ends, when a diff may be made against it.
    pub before: Option<String>,
}

/// What an edit did. Both texts have `\n` line ends.
pub(crate) struct Edited {
    pub version: FsVersion,
    pub before: String,
    pub after: String,
}

pub fn probe(path: &str) -> Result<Option<Probe>, FsError> {
    let Some(version) = version_of(path)? else {
        return Ok(None);
    };
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(Probe {
            version,
            is_file: metadata.is_file(),
            is_dir: metadata.is_dir(),
            size: metadata.len(),
            permissions: sys::kept_permissions(&metadata),
        })),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(FsError::io(&error, "stat", path)),
    }
}

/// `text.replaceAll("\r\n", "\n")`.
pub fn normalize_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn failure(code: FsErrorCode, verb: &str, target: &FsTarget, what: &str) -> FsError {
    let path = &target.display_path;
    FsError::new(code, format!("cannot {verb} \"{path}\": {what}"))
}

fn aborted(verb: &str) -> FsError {
    FsError::new(FsErrorCode::Aborted, format!("{verb} aborted"))
}

/// Opens a regular file to read it; anything else is refused before it is opened, so that a
/// pipe cannot make the call wait.
fn open_regular(target: &FsTarget, verb: &str) -> Result<File, FsError> {
    let path = &target.key;
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            File::open(path).map_err(|error| FsError::io(&error, "open", path))
        }
        Ok(_) => Err(failure(
            FsErrorCode::NotRegularFile,
            verb,
            target,
            "not a regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(failure(FsErrorCode::NotFound, verb, target, "not found"))
        }
        Err(error) => Err(FsError::io(&error, "stat", path)),
    }
}

/// The start of the file, which decides whether it is binary.
fn sample(file: &mut File, path: &str) -> Result<Vec<u8>, FsError> {
    let mut bytes = Vec::new();
    Read::by_ref(file)
        .take(BINARY_SAMPLE_BYTES as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| FsError::io(&error, "read", path))?;
    Ok(bytes)
}

/// Adds the rest of `file` to `bytes`, but never more than the longest text there can be.
fn read_rest(file: File, bytes: &mut Vec<u8>, path: &str) -> Result<(), FsError> {
    let room = (MAX_TEXT_BYTES + 1).saturating_sub(bytes.len() as u64);
    file.take(room)
        .read_to_end(bytes)
        .map_err(|error| FsError::io(&error, "read", path))?;
    if bytes.len() as u64 > MAX_TEXT_BYTES {
        return Err(FsError::new(
            FsErrorCode::IoError,
            format!("Cannot create a string longer than 0x{MAX_TEXT_BYTES:x} characters"),
        ));
    }
    Ok(())
}

/// The bytes as text, without a byte order mark, as `TextDecoder` reads them.
fn decode(bytes: Vec<u8>) -> Option<String> {
    let mut text = String::from_utf8(bytes).ok()?;
    if text.starts_with(BYTE_ORDER_MARK) {
        text.drain(..BYTE_ORDER_MARK.len());
    }
    Some(text)
}

/// The whole text of a regular file, as it is on the disk but for a byte order mark.
pub fn read_text(target: &FsTarget) -> Result<String, FsError> {
    let refused = |what| failure(FsErrorCode::NotText, "read", target, what);
    let mut file = open_regular(target, "read")?;
    let mut bytes = sample(&mut file, &target.key)?;
    if bytes.contains(&0) {
        return Err(refused("binary file"));
    }
    read_rest(file, &mut bytes, &target.key)?;
    decode(bytes).ok_or_else(|| refused("invalid UTF-8 text"))
}

/// The same text as [`read_text`], handed to `consume` in pieces, so that a file of any size
/// can be read through.
pub fn stream_text(
    target: &FsTarget,
    cancel: &CancelToken,
    consume: &mut dyn FnMut(&str),
) -> Result<(), FsError> {
    let refused = |what| failure(FsErrorCode::NotText, "read", target, what);
    let mut file = open_regular(target, "read")?;
    let mut buffer = sample(&mut file, &target.key)?;
    if buffer.contains(&0) {
        return Err(refused("binary file"));
    }
    let mut first = true;
    loop {
        if cancel.is_cancelled() {
            return Err(aborted("read"));
        }
        let complete = match std::str::from_utf8(&buffer) {
            Ok(_) => buffer.len(),
            // The last character goes on in the next piece.
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => return Err(refused("invalid UTF-8 text")),
        };
        let mut text =
            std::str::from_utf8(&buffer[..complete]).map_err(|_| refused("invalid UTF-8 text"))?;
        if first && !text.is_empty() {
            text = text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text);
            first = false;
        }
        consume(text);
        buffer.drain(..complete);
        let read = Read::by_ref(&mut file)
            .take(64 * 1024)
            .read_to_end(&mut buffer)
            .map_err(|error| FsError::io(&error, "read", &target.key))?;
        if read == 0 {
            return if buffer.is_empty() {
                Ok(())
            } else {
                Err(refused("invalid UTF-8 text"))
            };
        }
    }
}

/// The entries of a folder, in name order.
pub fn list_dir(host: &Host, target: &FsTarget) -> Result<Vec<Entry>, FsError> {
    let refused = |code, what| failure(code, "list", target, what);
    match probe(&target.key)? {
        None => return Err(refused(FsErrorCode::NotFound, "not found")),
        Some(found) if !found.is_dir => {
            return Err(refused(FsErrorCode::NotDirectory, "not a directory"));
        }
        Some(_) => {}
    }
    let scan = |error: io::Error| {
        if is_missing(&error) {
            refused(FsErrorCode::NotFound, "not found")
        } else if error.kind() == io::ErrorKind::PermissionDenied {
            refused(FsErrorCode::PermissionDenied, "permission denied")
        } else {
            let message = path_error_message(&error, "scandir", &target.key);
            failure(FsErrorCode::IoError, "list", target, &message)
        }
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(&target.key).map_err(scan)? {
        names.push(
            entry
                .map_err(scan)?
                .file_name()
                .to_string_lossy()
                .into_owned(),
        );
    }
    names.sort_by(|left, right| ubume_text::js::locale_compare(left, right));
    let mut entries = Vec::new();
    for name in names {
        let shown = host.join(&[&target.display_path, &name]);
        // A failure of the system says which child it was; the others are worded already.
        let child = |error: FsError| {
            if error.code == FsErrorCode::IoError {
                let message = format!("cannot list \"{shown}\": {}", error.message);
                FsError::new(FsErrorCode::IoError, message)
            } else {
                error
            }
        };
        let resolved = resolve(host, &target.key, &name).map_err(child)?;
        let found = probe(&resolved.key).map_err(child)?;
        entries.push(Entry {
            is_file: found.as_ref().is_some_and(|found| found.is_file),
            is_dir: found.as_ref().is_some_and(|found| found.is_dir),
            target: FsTarget {
                key: resolved.key,
                display_path: shown,
            },
            name,
        });
    }
    Ok(entries)
}

/// The lock of one file. Writes to a file from one process happen one after the other, so the
/// version check and the write of one cannot be split by another.
fn with_lock<T>(key: &str, work: impl FnOnce() -> T) -> T {
    static LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);
    let held = || LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    let lock = held().entry(key.to_string()).or_default().clone();
    let result = {
        let _turn = lock.lock().unwrap_or_else(PoisonError::into_inner);
        work()
    };
    let mut locks = held();
    // Two owners are the table and this call: nobody else is waiting.
    if Arc::strong_count(&lock) == 2 {
        locks.remove(key);
    }
    result
}

/// The only way this crate writes a file for a model: under the lock of the file, on the target
/// the policy allows, and only when the file is still in the state `intent` expects.
pub fn write_text(
    host: &Host,
    target: &FsTarget,
    content: &str,
    intent: &WriteIntent,
    policy: &SandboxPolicy,
) -> Result<FsVersion, FsError> {
    let cancel = CancelToken::new();
    write_file(host, target, content, intent, policy, &cancel).map(|written| written.version)
}

/// [`write_text`], also telling what was there.
pub(crate) fn write_file(
    host: &Host,
    target: &FsTarget,
    content: &str,
    intent: &WriteIntent,
    policy: &SandboxPolicy,
    cancel: &CancelToken,
) -> Result<Written, FsError> {
    with_lock(&target.key, || {
        let target = fence::writable_target(host, target, policy)?;
        let existing = probe(&target.key)?;
        let refused = |code, what| failure(code, "write", &target, what);
        let unobserved = || overwrite_refusal(&target);
        match (&existing, intent) {
            (Some(found), _) if !found.is_file => {
                return Err(refused(FsErrorCode::NotRegularFile, "not a regular file"));
            }
            (None, WriteIntent::ReplaceIfVersion(_)) => {
                return Err(refused(FsErrorCode::StaleVersion, "file no longer exists"));
            }
            (Some(found), WriteIntent::ReplaceIfVersion(version)) if found.version != *version => {
                return Err(refused(
                    FsErrorCode::StaleVersion,
                    "file changed since it was read",
                ));
            }
            (Some(_), WriteIntent::CreateIfAbsent) => return Err(unobserved()),
            _ => {}
        }
        let before = match &existing {
            Some(_) if (content.len() as u64) < DIFF_BASIS_MAX_BYTES => read_for_diff(&target.key),
            _ => None,
        };
        let created = existing.is_none();
        let create_only = matches!(intent, WriteIntent::CreateIfAbsent);
        let permissions = existing.map(|found| found.permissions);
        publish(&target, content, permissions, create_only, cancel)?;
        Ok(Written {
            version: version_after(&target.key)?,
            created,
            before,
        })
    })
}

/// Reads the file, which must still have `version`, gives its text with `\n` line ends to
/// `apply`, and writes the answer back with the line ends the file mostly had.
pub(crate) fn edit_file(
    host: &Host,
    target: &FsTarget,
    version: &FsVersion,
    policy: &SandboxPolicy,
    cancel: &CancelToken,
    apply: impl FnOnce(&str) -> Result<String, FsError>,
) -> Result<Edited, FsError> {
    with_lock(&target.key, || {
        let target = fence::writable_target(host, target, policy)?;
        let refused = |code, what| failure(code, "edit", &target, what);
        let changed = || refused(FsErrorCode::StaleVersion, "file changed since it was read");
        let existing = probe(&target.key)?.ok_or_else(changed)?;
        if !existing.is_file {
            return Err(refused(FsErrorCode::NotRegularFile, "not a regular file"));
        }
        if existing.version != *version {
            return Err(changed());
        }
        let binary = || refused(FsErrorCode::NotText, "binary file");
        let mut file = open_regular(&target, "edit")?;
        let mut bytes = sample(&mut file, &target.key)?;
        if bytes.contains(&0) {
            return Err(binary());
        }
        read_rest(file, &mut bytes, &target.key)?;
        if bytes.contains(&0) {
            return Err(binary());
        }
        let raw =
            decode(bytes).ok_or_else(|| refused(FsErrorCode::NotText, "invalid UTF-8 text"))?;
        let start = ubume_text::js::slice(&raw, 0, 4096);
        let crlf = start.matches("\r\n").count();
        let uses_crlf = crlf > start.matches('\n').count() - crlf;
        let before = normalize_line_endings(&raw);
        let after = apply(&before)?;
        let content = if uses_crlf {
            normalize_line_endings(&after).replace('\n', "\r\n")
        } else {
            after.clone()
        };
        publish(&target, &content, Some(existing.permissions), false, cancel)?;
        Ok(Edited {
            version: version_after(&target.key)?,
            before,
            after,
        })
    })
}

fn version_after(key: &str) -> Result<FsVersion, FsError> {
    Ok(version_of(key)?.unwrap_or_else(|| FsVersion(format!("missing:{key}"))))
}

/// The old text for a diff. Whatever cannot be shown simply has none.
fn read_for_diff(path: &str) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() >= DIFF_BASIS_MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(metadata.len() + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 != metadata.len() || bytes.contains(&0) {
        return None;
    }
    decode(bytes).map(|text| normalize_line_endings(&text))
}

/// Puts `content` at the key of `target`: written and synced in a private folder beside it,
/// then hard linked (which fails when anything is there) or renamed over it.
fn publish(
    target: &FsTarget,
    content: &str,
    permissions: Option<fs::Permissions>,
    create_only: bool,
    cancel: &CancelToken,
) -> Result<(), FsError> {
    if cancel.is_cancelled() {
        return Err(aborted("write"));
    }
    let path = Path::new(&target.key);
    let folder = path.parent().unwrap_or(path);
    fs::create_dir_all(folder)
        .map_err(|error| FsError::io(&error, "mkdir", &folder.to_string_lossy()))?;
    if cancel.is_cancelled() {
        return Err(aborted("write"));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let staging = folder.join(format!(
        ".{name}.{}.{}.tmpdir",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    sys::create_private_dir(&staging)
        .map_err(|error| FsError::io(&error, "mkdir", &staging.to_string_lossy()))?;
    let temporary = staging.join(format!("{name}.tmp"));
    let replaced = permissions.map(|permissions| (path, permissions));
    let replaces = replaced.is_some();
    let result = stage(&temporary, content, replaced, cancel).and_then(|()| {
        if create_only {
            link_into_place(&temporary, target)
        } else if replaces {
            sys::replace(&temporary, path)
                .map_err(|error| FsError::io(&error, "rename", &target.key))
        } else {
            fs::rename(&temporary, path).map_err(|error| FsError::io(&error, "rename", &target.key))
        }
    });
    match (result, fs::remove_dir_all(&staging)) {
        (Err(error), Err(cleanup)) => Err(FsError::new(
            FsErrorCode::NotFound,
            format!(
                "write failed ({}) and temp cleanup failed ({cleanup})",
                error.message
            ),
        )),
        // A file that is in place stays written when its folder is left behind.
        (result, _) => result,
    }
}

/// Writes the temporary file. Nobody can read it who could not read the file it replaces, and
/// a new one is private.
fn stage(
    temporary: &Path,
    content: &str,
    replaced: Option<(&Path, fs::Permissions)>,
    cancel: &CancelToken,
) -> Result<(), FsError> {
    let shown = temporary.to_string_lossy();
    let failed = |syscall: &str, error: io::Error| FsError::io(&error, syscall, &shown);
    let mut file = sys::create_private_file(temporary).map_err(|error| failed("open", error))?;
    if let Some((path, _)) = &replaced {
        sys::copy_access(path, temporary).map_err(|error| failed("chmod", error))?;
    }
    file.write_all(content.as_bytes())
        .map_err(|error| failed("write", error))?;
    file.sync_all().map_err(|error| failed("fsync", error))?;
    if let Some((_, permissions)) = replaced {
        file.set_permissions(permissions)
            .map_err(|error| failed("fchmod", error))?;
    }
    if cancel.is_cancelled() {
        return Err(aborted("write"));
    }
    Ok(())
}

fn overwrite_refusal(target: &FsTarget) -> FsError {
    let path = &target.display_path;
    FsError::new(
        FsErrorCode::NotObserved,
        format!("cannot overwrite existing \"{path}\" without reading it first"),
    )
}

/// Gives the temporary file its name, unless something has that name already.
fn link_into_place(temporary: &Path, target: &FsTarget) -> Result<(), FsError> {
    let path = &target.key;
    let Err(error) = fs::hard_link(temporary, path) else {
        return Ok(());
    };
    let unwritten = |what: String| failure(FsErrorCode::IoError, "write", target, &what);
    match fs::symlink_metadata(path) {
        Ok(found) if !found.is_file() => Err(failure(
            FsErrorCode::NotRegularFile,
            "write",
            target,
            "not a regular file",
        )),
        Ok(_) => Err(overwrite_refusal(target)),
        Err(other) if !is_missing(&other) => {
            Err(unwritten(path_error_message(&other, "lstat", path)))
        }
        Err(_) if error.kind() == io::ErrorKind::AlreadyExists => Err(overwrite_refusal(target)),
        Err(_) => Err(unwritten(format!(
            "{} -> '{path}'",
            path_error_message(&error, "link", &temporary.to_string_lossy())
        ))),
    }
}
