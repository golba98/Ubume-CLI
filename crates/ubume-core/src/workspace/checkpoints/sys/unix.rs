//! Unix permission bits and `stat` identity.

use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Opens `path` for writing, creating it with permission bits `mode` (less the umask). With
/// `exclusive` an existing file is an error; otherwise it is truncated and keeps its bits.
pub(crate) fn create_file(path: &Path, mode: u32, exclusive: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).mode(mode);
    if exclusive {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    options.open(path)
}

/// Sets the permission bits of `path`.
pub(crate) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    std::fs::set_permissions(path, Permissions::from_mode(mode))
}

/// The permission bits of a file: `stat.mode & 0o777`.
pub(crate) fn mode_bits(metadata: &Metadata) -> u32 {
    metadata.mode() & 0o777
}

/// `ino:size:mtimeNs:ctimeNs` of `path`, following links, as a `bigint` stat gives them.
pub(crate) fn stat_revision(path: &Path) -> io::Result<String> {
    let metadata = std::fs::metadata(path)?;
    let nanos = |seconds: i64, nanoseconds: i64| {
        i128::from(seconds) * 1_000_000_000 + i128::from(nanoseconds)
    };
    Ok(format!(
        "{}:{}:{}:{}",
        metadata.ino(),
        metadata.size(),
        nanos(metadata.mtime(), metadata.mtime_nsec()),
        nanos(metadata.ctime(), metadata.ctime_nsec()),
    ))
}

/// The modification and change times, size and inode of a file.
pub(crate) fn file_identity(metadata: &Metadata) -> super::FileIdentity {
    let millis =
        |seconds: i64, nanoseconds: i64| seconds as f64 * 1000.0 + nanoseconds as f64 / 1e6;
    super::FileIdentity {
        mtime_ms: millis(metadata.mtime(), metadata.mtime_nsec()),
        ctime_ms: millis(metadata.ctime(), metadata.ctime_nsec()),
        size: metadata.size(),
        ino: metadata.ino(),
    }
}
