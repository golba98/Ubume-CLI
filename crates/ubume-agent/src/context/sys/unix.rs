use std::fs::{self, DirBuilder, Metadata};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::Path;

pub(in crate::context) fn create_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

fn user() -> u32 {
    // SAFETY: `geteuid` takes nothing and touches no memory.
    unsafe { libc::geteuid() }
}

/// Owned by this user and not writable by the group or others.
pub(in crate::context) fn is_private(found: &Metadata) -> bool {
    found.uid() == user() && found.mode() & 0o022 == 0
}

/// Whether nobody else can put something else in the place of `path`: no ancestor is writable by
/// others, unless it is sticky and what lies in it is this user's.
pub(in crate::context) fn has_protected_ancestors(path: &Path) -> bool {
    let Ok(mut child) = fs::symlink_metadata(path) else {
        return false;
    };
    for folder in path.ancestors().skip(1) {
        let Ok(found) = fs::symlink_metadata(folder) else {
            return false;
        };
        let open = found.mode() & 0o022 != 0;
        let sticky = found.mode() & 0o1000 != 0;
        if !found.is_dir() || open && (!sticky || child.uid() != user()) {
            return false;
        }
        child = found;
    }
    true
}
