//! What publishing a new log durably asks of the operating system. Both are what
//! `dsh-session-persistence-jsonl` does: a hard link and folder syncs, or on Windows a
//! write-through move.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(super) use unix::{publish, sync_dir};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{publish, sync_dir};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishing_never_replaces_a_file_that_is_there() {
        let folder = tempfile::tempdir().unwrap();
        let (staged, target) = (folder.path().join("a.tmp"), folder.path().join("a"));
        std::fs::write(&staged, "first").unwrap();
        publish(&staged, &target).unwrap();
        sync_dir(folder.path()).unwrap();
        std::fs::write(folder.path().join("b.tmp"), "second").unwrap();
        let again = publish(&folder.path().join("b.tmp"), &target).unwrap_err();
        assert_eq!(again.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "first");
    }
}
