//! The projects the user trusts. A project's own `.codex/config.toml` is applied only when
//! its root is listed in `ubume-trust.json` in the Codex home.
//!
//! Roots are stored and compared by canonical path: links are resolved when the folder
//! exists, and on macOS and Windows the path is lowercased. Roots read from the file are
//! canonicalized again, so entries saved by an older version still match.
//!
//! The file is JSON indented by two spaces, without a trailing newline:
//! `{"trustedProjectRoots": [...]}`. A legacy `codexa-trust.json` is copied to the new name
//! the first time it is read, and left in place. A missing, unreadable or corrupt file
//! counts as an empty list, and failed writes are ignored.

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;

use ubume_json::{Object, Value};
use ubume_text::js;

use super::atomic_file::{write_json_file_atomic, write_text_file_if_absent};
use super::settings::{get_legacy_codexa_trust_store_file, get_ubume_trust_store_file};
use crate::env::Platform;
use crate::host::Host;
use crate::workspace::workspace_root::{normalize_workspace_root, strip_verbatim_prefix};

/// Where `path` is on disk: a relative path is taken from the host's working directory, as
/// the reference's file calls take it from the process's.
pub(crate) fn disk_path(host: &Host, path: &str) -> PathBuf {
    let flavor = host.flavor();
    if flavor.is_absolute(path) {
        PathBuf::from(path)
    } else {
        PathBuf::from(flavor.resolve(&host.cwd, &[path]))
    }
}

/// Whether anything (file or folder) exists at `path`, as Node's `existsSync` answers.
pub(crate) fn path_exists(host: &Host, path: &str) -> bool {
    !path.is_empty() && fs::metadata(disk_path(host, path)).is_ok()
}

/// The message Node gives for a failed file read, such as
/// `ENOENT: no such file or directory, open '/x'`. `syscall` is the step that failed.
pub(crate) fn node_fs_error_message(error: &io::Error, syscall: &str, path: &str) -> String {
    let (code, description) = match (error.raw_os_error(), error.kind()) {
        (Some(1), _) => ("EPERM", "operation not permitted"),
        (_, io::ErrorKind::NotFound) => ("ENOENT", "no such file or directory"),
        (_, io::ErrorKind::PermissionDenied) => ("EACCES", "permission denied"),
        (_, io::ErrorKind::IsADirectory) => ("EISDIR", "illegal operation on a directory"),
        (_, io::ErrorKind::NotADirectory) => ("ENOTDIR", "not a directory"),
        (_, io::ErrorKind::InvalidFilename) => ("ENAMETOOLONG", "name too long"),
        _ => return error.to_string(),
    };
    if syscall == "open" {
        format!("{code}: {description}, {syscall} '{path}'")
    } else {
        format!("{code}: {description}, {syscall}")
    }
}

/// `readFileSync(path, "utf-8")`: the file's text with invalid UTF-8 replaced, or the
/// message Node would throw.
pub(crate) fn read_text_file(host: &Host, path: &str) -> Result<String, String> {
    let mut file = fs::File::open(disk_path(host, path))
        .map_err(|error| node_fs_error_message(&error, "open", path))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| node_fs_error_message(&error, "read", path))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `realpathSync(path)`: the path with every link resolved, or the message of the failure.
pub(crate) fn real_path(host: &Host, path: &str) -> Result<String, String> {
    fs::canonicalize(disk_path(host, path))
        .map(|real| strip_verbatim_prefix(&real.to_string_lossy()))
        .map_err(|error| node_fs_error_message(&error, "lstat", path))
}

/// Whether trust is compared without regard to case: macOS and Windows file systems are
/// usually case-insensitive.
pub(crate) fn folds_case(platform: Platform) -> bool {
    matches!(platform, Platform::Darwin | Platform::Win32)
}

/// A canonical root as the trust store keeps it: lowercased where file names ignore case.
pub(crate) fn fold_trusted_root(platform: Platform, canonical: String) -> String {
    if folds_case(platform) {
        canonical.to_lowercase()
    } else {
        canonical
    }
}

/// How the trust store spells `project_root`: normalized, with links resolved when the folder
/// exists (an alias and the real folder are one project), and lowercased on macOS and Windows.
pub(crate) fn canonicalize_trusted_root(host: &Host, project_root: &str) -> String {
    let normalized = normalize_workspace_root(project_root, host);
    let canonical = match real_path(host, &normalized) {
        Ok(real) => normalize_workspace_root(&real, host),
        // The folder may not exist (yet): the normalized spelling stands.
        Err(_) => normalized,
    };
    fold_trusted_root(host.platform, canonical)
}

/// The trusted roots a parsed trust file lists: non-blank strings, each canonicalized again
/// (a root saved by an older version, as an alias or in mixed case, is read as today's
/// spelling), first spelling of each kept.
fn parse_trust_store_data(data: &Value, host: &Host) -> Vec<String> {
    let roots = match data {
        Value::Object(record) => record.get("trustedProjectRoots"),
        _ => None,
    };
    let Some(Value::Array(roots)) = roots else {
        return Vec::new();
    };
    let mut unique: Vec<String> = Vec::new();
    for value in roots {
        let Value::String(text) = value else {
            continue;
        };
        if js::trim(text).is_empty() {
            continue;
        }
        let root = canonicalize_trusted_root(host, text);
        if !unique.contains(&root) {
            unique.push(root);
        }
    }
    unique
}

/// The trust file's JSON for `roots`.
fn trust_store_value(roots: &[String]) -> Value {
    let mut object = Object::new();
    object.insert(
        "trustedProjectRoots".to_string(),
        Value::Array(roots.iter().cloned().map(Value::String).collect()),
    );
    Value::Object(object)
}

/// Reads the trusted roots, copying a legacy file to the current name when only the legacy
/// one exists.
fn load_trust_store(host: &Host) -> Vec<String> {
    let ubume_file = get_ubume_trust_store_file(host);
    let legacy_file = get_legacy_codexa_trust_store_file(host);

    let text = if path_exists(host, &ubume_file) {
        read_text_file(host, &ubume_file)
    } else if path_exists(host, &legacy_file) {
        read_text_file(host, &legacy_file).map(|legacy| migrate_legacy(host, &ubume_file, legacy))
    } else {
        return Vec::new();
    };
    text.ok()
        .and_then(|text| ubume_json::parse(&text).ok())
        .map(|data| parse_trust_store_data(&data, host))
        .unwrap_or_default()
}

/// Writes the legacy list to the current file unless one appeared meanwhile, and returns the
/// text to read: the legacy text, or the current file's when it already existed.
fn migrate_legacy(host: &Host, ubume_file: &str, legacy_text: String) -> String {
    let Ok(data) = ubume_json::parse(&legacy_text) else {
        return legacy_text;
    };
    let parsed = trust_store_value(&parse_trust_store_data(&data, host));
    let content = ubume_json::stringify_pretty(&parsed);
    match write_text_file_if_absent(&disk_path(host, ubume_file), &content) {
        Ok(false) => read_text_file(host, ubume_file).unwrap_or(legacy_text),
        Ok(true) | Err(_) => legacy_text,
    }
}

/// Whether the project at `project_root` is trusted. A blank root never is.
pub fn is_project_trusted(host: &Host, project_root: &str) -> bool {
    if js::trim(project_root).is_empty() {
        return false;
    }
    let canonical = canonicalize_trusted_root(host, project_root);
    load_trust_store(host).contains(&canonical)
}

/// Marks the project at `project_root` as trusted or not, and saves the list. A blank root
/// is ignored, and a failed write is too.
pub fn set_project_trust(host: &Host, project_root: &str, trusted: bool) {
    if js::trim(project_root).is_empty() {
        return;
    }
    let canonical = canonicalize_trusted_root(host, project_root);
    let mut roots = load_trust_store(host);
    if trusted {
        if !roots.contains(&canonical) {
            roots.push(canonical);
        }
    } else {
        roots.retain(|value| *value != canonical);
    }
    let path = disk_path(host, &get_ubume_trust_store_file(host));
    let _ = write_json_file_atomic(&path, &trust_store_value(&roots));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_are_lowercased_on_macos_and_windows_only() {
        for (platform, folded) in [
            (Platform::Darwin, true),
            (Platform::Win32, true),
            (Platform::Linux, false),
            (Platform::Other, false),
        ] {
            let got = fold_trusted_root(platform, "/Work/Repo/İ".to_string());
            let want = if folded {
                "/work/repo/i\u{307}"
            } else {
                "/Work/Repo/İ"
            };
            assert_eq!(got, want, "{platform:?}");
            assert_eq!(folds_case(platform), folded);
        }
    }
}
