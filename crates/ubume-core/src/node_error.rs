//! The text Node gives a failed file-system call, such as
//! `ENOENT: no such file or directory, lstat '/x'`. The reference shows these messages to
//! the user, so the port has to word them the same way.

use std::io;

/// Node's code and description for `error`, when it is one of the failures a file-system
/// call ordinarily reports.
pub fn code_and_description(error: &io::Error) -> Option<(&'static str, &'static str)> {
    use io::ErrorKind as Kind;
    if crate::sys::is_symlink_loop(error) {
        return Some(("ELOOP", "too many symbolic links encountered"));
    }
    Some(match (error.raw_os_error(), error.kind()) {
        (Some(1), _) => ("EPERM", "operation not permitted"),
        (_, Kind::NotFound) => ("ENOENT", "no such file or directory"),
        (_, Kind::PermissionDenied) => ("EACCES", "permission denied"),
        (_, Kind::IsADirectory) => ("EISDIR", "illegal operation on a directory"),
        (_, Kind::NotADirectory) => ("ENOTDIR", "not a directory"),
        (_, Kind::InvalidFilename) => ("ENAMETOOLONG", "name too long"),
        (_, Kind::ReadOnlyFilesystem) => ("EROFS", "read-only file system"),
        (_, Kind::AlreadyExists) => ("EEXIST", "file already exists"),
        (_, Kind::DirectoryNotEmpty) => ("ENOTEMPTY", "directory not empty"),
        (_, Kind::ResourceBusy) => ("EBUSY", "resource busy or locked"),
        (_, Kind::StorageFull) => ("ENOSPC", "no space left on device"),
        (_, Kind::CrossesDevices) => ("EXDEV", "cross-device link not permitted"),
        _ => return None,
    })
}

/// The message of a failed call that names a path: `CODE: description, syscall 'path'`.
/// A failure Node has no wording for here keeps the system's own text.
pub fn path_error_message(error: &io::Error, syscall: &str, path: &str) -> String {
    match code_and_description(error) {
        Some((code, description)) => format!("{code}: {description}, {syscall} '{path}'"),
        None => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_failures_are_worded_as_node_words_them() {
        let missing = std::fs::symlink_metadata("/definitely/not/here").unwrap_err();
        assert_eq!(
            path_error_message(&missing, "lstat", "/definitely/not/here"),
            "ENOENT: no such file or directory, lstat '/definitely/not/here'"
        );
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert_eq!(
            path_error_message(&denied, "open", "/x"),
            "EACCES: permission denied, open '/x'"
        );
        let odd = io::Error::other("odd");
        assert_eq!(path_error_message(&odd, "open", "/x"), "odd");
    }
}
