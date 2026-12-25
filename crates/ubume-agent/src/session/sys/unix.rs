use std::fs::{self, File};
use std::io;
use std::path::Path;

/// Gives the synced file `staged` the name `target`, which must be free.
pub(in crate::session) fn publish(staged: &Path, target: &Path) -> io::Result<()> {
    fs::hard_link(staged, target)
}

/// Makes a new entry of a folder durable.
pub(in crate::session) fn sync_dir(folder: &Path) -> io::Result<()> {
    File::open(folder)?.sync_all()
}
