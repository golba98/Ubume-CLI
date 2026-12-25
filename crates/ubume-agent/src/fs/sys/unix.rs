//! File identity and private files on Unix.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// The disk and the file number of what `path` names, following links.
pub(crate) fn identity(path: &Path) -> io::Result<(u64, u64)> {
    let metadata = std::fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

/// A text that changes whenever the file is replaced, written or given other attributes.
pub(crate) fn version(_path: &Path, metadata: &Metadata) -> io::Result<String> {
    let nanoseconds =
        |seconds: i64, rest: i64| i128::from(seconds) * 1_000_000_000 + i128::from(rest);
    Ok(format!(
        "{}:{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.size(),
        nanoseconds(metadata.mtime(), metadata.mtime_nsec()),
        nanoseconds(metadata.ctime(), metadata.ctime_nsec()),
    ))
}

/// Makes a folder only its owner can enter.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)?;
    // The mode asked for is cut by the umask.
    fs::set_permissions(path, Permissions::from_mode(0o700))
}

/// Makes a file only its owner can read, where there is none.
pub(crate) fn create_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    let file = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

/// The permissions of a file that the file replacing it gets.
pub(crate) fn kept_permissions(metadata: &Metadata) -> Permissions {
    Permissions::from_mode(metadata.mode() & 0o777)
}

/// Gives the empty file `to` the access list of `from`. Here the mode says it all, and it is
/// set once the content is written.
pub(crate) fn copy_access(_from: &Path, _to: &Path) -> io::Result<()> {
    Ok(())
}

/// Puts `replacement` in the place of the file `replaced`.
pub(crate) fn replace(replacement: &Path, replaced: &Path) -> io::Result<()> {
    fs::rename(replacement, replaced)
}
