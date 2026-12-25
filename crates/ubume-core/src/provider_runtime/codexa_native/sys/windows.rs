//! Windows: file modes do not apply; the diagnostics file is opened for appending as is.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

/// Opens `path` for appending, creating it when it is missing.
pub(crate) fn open_private_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().append(true).create(true).open(path)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn a_diagnostics_file_is_appended_to() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("codexa-native.jsonl");
        open_private_append(&path)
            .unwrap()
            .write_all(b"a\n")
            .unwrap();
        open_private_append(&path)
            .unwrap()
            .write_all(b"b\n")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nb\n");
    }
}
