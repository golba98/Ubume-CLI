//! The file-system calls checkpoints and saved conversations need that the standard library
//! does not offer the same way on every platform: creating a file with given permission bits,
//! changing those bits, reading them, and the identity of a file as the reference's `stat`
//! reports it.

/// What identifies a file's current content without reading it: modification and change
/// times in milliseconds, size and inode, as `stat` reports them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FileIdentity {
    /// `stat.mtimeMs`.
    pub mtime_ms: f64,
    /// `stat.ctimeMs`.
    pub ctime_ms: f64,
    /// `stat.size`.
    pub size: u64,
    /// `stat.ino`.
    pub ino: u64,
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{create_file, file_identity, mode_bits, set_mode, stat_revision};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{create_file, file_identity, mode_bits, set_mode, stat_revision};

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn a_new_file_gets_the_requested_bits_and_refuses_to_replace() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        let mut file = create_file(&path, 0o640, true).unwrap();
        file.write_all(b"one").unwrap();
        drop(file);
        assert!(create_file(&path, 0o600, true).is_err());
        let metadata = std::fs::metadata(&path).unwrap();
        if cfg!(unix) {
            assert_eq!(mode_bits(&metadata), 0o640);
        }
        // Opening an existing file without `exclusive` truncates it and keeps its bits.
        drop(create_file(&path, 0o600, false).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"");
        assert_eq!(
            mode_bits(&std::fs::metadata(&path).unwrap()),
            mode_bits(&metadata)
        );
    }

    #[test]
    fn bits_can_be_changed() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        std::fs::write(&path, "x").unwrap();
        set_mode(&path, 0o444).unwrap();
        let read_only = mode_bits(&std::fs::metadata(&path).unwrap());
        assert_eq!(read_only & 0o222, 0);
        set_mode(&path, 0o755).unwrap();
        let writable = mode_bits(&std::fs::metadata(&path).unwrap());
        assert_ne!(writable & 0o200, 0);
        if cfg!(unix) {
            assert_eq!(writable, 0o755);
        }
    }

    #[test]
    fn an_identity_changes_with_the_content() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        std::fs::write(&path, "1").unwrap();
        let first = file_identity(&std::fs::metadata(&path).unwrap());
        assert_eq!(first.size, 1);
        assert!(first.mtime_ms > 0.0);
        std::fs::write(&path, "22").unwrap();
        assert_ne!(file_identity(&std::fs::metadata(&path).unwrap()), first);
    }

    #[test]
    fn a_revision_names_inode_size_and_both_times() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        std::fs::write(&path, "12345").unwrap();
        let revision = stat_revision(&path).unwrap();
        let parts: Vec<&str> = revision.split(':').collect();
        assert_eq!(parts.len(), 4, "{revision}");
        assert_eq!(parts[1], "5");
        assert!(
            parts.iter().all(|part| part.parse::<i128>().is_ok()),
            "{revision}"
        );
        assert_eq!(stat_revision(&path).unwrap(), revision);
        std::fs::write(&path, "123456").unwrap();
        assert_ne!(stat_revision(&path).unwrap(), revision);
        assert!(stat_revision(&root.path().join("missing")).is_err());
    }
}
