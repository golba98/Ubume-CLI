use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

/// Windows has no modes; the folder inherits who may use it from its parent.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

pub fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// What Node's `chmod(path, 0o400)` does on Windows.
pub fn make_read_only(path: &Path) -> io::Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions)
}

/// Windows cannot open a folder to sync it; NTFS journals its own entries.
pub fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}
